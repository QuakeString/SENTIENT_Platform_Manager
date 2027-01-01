// Copyright © 2016-2026 The SENTIENT Authors

//! Files (mockup C1–C7): this computer on the left, the open instance on the
//! right (over SFTP on its SSH sign-in). With this computer open there is one
//! pane, full width (two of the same computer made no sense, his rc12-22
//! note): copy, cut and paste work inside it. Drag between the panes, Ctrl+C / Ctrl+V (folders too), rename,
//! new folder and delete with a confirmation. Copies run in the background
//! (crate::manager::files::transfers). A folder the account may not change
//! is read only, with "Open as administrator" on a server (sudo, its
//! password asked once).
//! Back, Forward and Up beside the path bar keep a history per pane; the
//! bar turns into a text field for a typed path (Ctrl+L), checked where the
//! pane's files are before the pane goes there. Ctrl+F turns it into a
//! search of the folder and its subfolders ([`find`]); typing in the list
//! jumps to the item that fits. Each pane shows its items as details, a
//! list or a grid; only what is in view is drawn.

pub(crate) mod find;
pub(crate) mod fs;
pub(crate) mod transfers;

use gpui_kit::component::scroll::ScrollableElement as _;
use std::collections::BTreeSet;
use std::ops::Range;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use gpui_kit::component::{
    ActiveTheme, Disableable as _, Icon, IconName, h_flex, v_flex,
    button::ButtonVariants as _,
    input::{Input, InputEvent, InputState},
    menu::{ContextMenuExt as _, PopupMenuItem},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use self::find::Query;
use self::fs::{Entry, Fs, Listing, Place, Shortcut};
use self::transfers::{Request, Transfers};
use self::transfers::size_label as bytes_label;
use crate::ui::{self, Tone};

const ROW_H: f32 = 34.;
/// Size, Modified and Owner: their widths until dragged.
const COLS: [f32; 3] = [84., 110., 70.];
/// The Name column never gets narrower than this; the others go first
/// (Owner, then Size, then Modified).
const NAME_MIN: f32 = 160.;
const COL_GAP: f32 = 8.;
/// A pane is never narrower than this beside the other.
const PANE_MIN: f32 = 320.;
/// The splitter between the panes.
const GUTTER: f32 = crate::theme::PAGE_GAP;
/// The panes' side padding (the layout test's card padding).
const PANE_PX: f32 = 16.;

/// What Ctrl+C took.
#[derive(Clone)]
struct Clip {
    place: Place,
    admin: bool,
    /// The items, by the folder they are in.
    from: Vec<(String, Vec<String>)>,
    /// Cut: the paste moves (a rename on the same computer).
    cut: bool,
}

struct ClipSlot(Option<Clip>);
impl Global for ClipSlot {}

/// What a drag carries (and draws by the pointer, C2).
#[derive(Clone)]
struct Drag {
    side: usize,
    names: Vec<String>,
    dir: bool,
}

impl Render for Drag {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        drag_card(cx.theme(), &self.names, self.dir)
    }
}

fn drag_card(theme: &gpui_kit::component::Theme, names: &[String], dir: bool) -> Div {
    h_flex()
        .w(px(260.))
        .p(px(16.))
        .gap(px(16.))
        .items_center()
        .rounded(px(8.))
        .bg(theme.background)
        .border_1()
        .border_color(theme.primary)
        .shadow_lg()
        .child(file_icon(dir).size(px(48.)).text_color(if dir { folder_color() } else { theme.foreground }))
        .child(div().flex_1().min_w_0().text_sm().child(names.first().cloned().unwrap_or_default()))
        .when(names.len() > 1, |c| {
            c.child(div().flex_shrink_0().px(px(7.)).rounded_full().bg(theme.primary).text_color(theme.primary_foreground).text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).child(names.len().to_string()))
        })
}

/// How a pane shows its items.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum View {
    Details,
    List,
    Grid,
}

impl View {
    const ALL: [View; 3] = [View::Details, View::List, View::Grid];
    fn of(n: u8) -> View {
        Self::ALL[usize::from(n).min(2)]
    }
    /// The narrowest an item may be (Details: a row).
    fn item_w(self) -> f32 {
        match self {
            View::Details => f32::MAX,
            View::List => 204.,
            View::Grid => 104.,
        }
    }
    /// An item's height; `found`: with the folder it is in under its name.
    fn item_h(self, found: bool) -> f32 {
        match (self, found) {
            (View::Details, false) => ROW_H,
            (View::Details, true) => 48.,
            (View::List, false) => 30.,
            (View::List, true) => 46.,
            (View::Grid, false) => 108.,
            (View::Grid, true) => 126.,
        }
    }
    fn label(self) -> &'static str {
        match self {
            View::Details => t!("Details"),
            View::List => t!("List"),
            View::Grid => t!("Grid"),
        }
    }
    fn icon(self) -> &'static str {
        match self {
            View::Details => "icons/view-details.svg",
            View::List => "icons/view-list.svg",
            View::Grid => "icons/view-grid.svg",
        }
    }
}

/// The search of a pane: the open folder filtered as it is typed, and what
/// its subfolders hold, as it is found.
struct Search {
    input: Entity<InputState>,
    text: String,
    found: Vec<find::Found>,
    running: bool,
    /// There were more than [`find::MAX`].
    more: bool,
    error: Option<String>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    seq: u64,
    /// Best first, until a header is clicked.
    by_fit: bool,
}

impl Drop for Search {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Letters typed in the list: the item that fits is picked.
struct Jump {
    text: String,
    at: std::time::Instant,
    /// Nothing fits: the selection stays.
    none: bool,
}

/// How long typed letters are kept after the last one.
const JUMP_FOR: std::time::Duration = std::time::Duration::from_millis(1500);

/// What a pane shows, in order: the folder's items, then (searching) the
/// subfolders'. An item below the folder has its path from it as its name.
struct Shown {
    rows: Vec<Entry>,
    /// How many of them are in the folder itself.
    here: usize,
}

/// A line of a pane's list, as the virtual list draws it.
enum Line {
    NewFolder,
    Heading(&'static str),
    Items(Range<usize>),
    /// Copies arriving here.
    Arriving(Range<usize>),
    Skeleton(usize),
}

struct Pane {
    place: Place,
    admin: bool,
    /// Where "Open as administrator" was asked: leaving it drops the rights,
    /// so nothing elsewhere is made as root by accident.
    admin_root: String,
    conn: Arc<Mutex<Option<Box<dyn Fs>>>>,
    path: String,
    listing: Option<Listing>,
    loading: bool,
    error: Option<String>,
    shortcuts: Vec<Shortcut>,
    selected: BTreeSet<String>,
    anchor: Option<usize>,
    focus: FocusHandle,
    rename: Option<(String, Entity<InputState>)>,
    new_folder: Option<Entity<InputState>>,
    seq: u64,
    /// Folders listed (or read ahead) in the last CACHE_FOR, by path: shown
    /// at once when opened, while they are listed again behind.
    seen: std::collections::HashMap<String, (Listing, std::time::Instant)>,
    /// The folder last loaded, while another one loads in its place (the
    /// path bar already shows the new one): it comes back when that fails.
    back: Option<Listing>,
    /// Requests of the page waiting for the connection: reading ahead
    /// gives way to them.
    waiting: Arc<std::sync::atomic::AtomicUsize>,
    /// Reading ahead's round: a navigation moves it on, which stops it.
    ahead: Arc<std::sync::atomic::AtomicU64>,
    /// A re-list failed while the listing read before still shows.
    stale: Option<String>,
    /// When the listing last came back (HH:MM).
    updated_at: Option<String>,
    /// Size, Modified, Owner widths (dragged in the header).
    cols: [f32; 3],
    /// The pane's width as last drawn (which columns fit).
    width: Rc<std::cell::Cell<f32>>,
    /// The column the rows are sorted by, and backwards (kept from folder
    /// to folder; Name, ascending, at first).
    sort: SortCol,
    desc: bool,
    /// Back and Forward: the folders left, newest last.
    hist: Vec<String>,
    fwd: Vec<String>,
    /// The path bar as a text field (a click on its empty part, Ctrl+L).
    edit: Option<Entity<InputState>>,
    /// Why the typed path did not open (the field stays, the folder too).
    edit_error: Option<String>,
    /// The typed path is being checked (on the server, for a server).
    checking: bool,
    view: View,
    search: Option<Search>,
    jump: Option<Jump>,
    scroll: gpui_kit::component::VirtualListScrollHandle,
    /// Raised whenever what it shows may have changed (the listing, the
    /// search): [`Pane::shown_rows`] is made again.
    rev: u64,
    #[allow(clippy::type_complexity)]
    memo: std::cell::RefCell<Option<((u64, SortCol, bool), Rc<Shown>)>>,
    /// The end of a selection that moves (Shift and the arrow keys).
    lead: Option<usize>,
    /// Items in a line, as last drawn.
    across: Rc<std::cell::Cell<usize>>,
    /// Bring this item into view at the next draw.
    reveal: Option<String>,
}

impl Pane {
    fn new(place: Place, cx: &mut Context<FilesPage>) -> Pane {
        Pane {
            place,
            admin: false,
            admin_root: String::new(),
            conn: Arc::new(Mutex::new(None)),
            path: String::new(),
            listing: None,
            loading: true,
            error: None,
            shortcuts: Vec::new(),
            selected: BTreeSet::new(),
            anchor: None,
            focus: cx.focus_handle(),
            rename: None,
            new_folder: None,
            seq: 0,
            seen: Default::default(),
            back: None,
            waiting: Default::default(),
            ahead: Default::default(),
            stale: None,
            updated_at: None,
            cols: COLS,
            width: Rc::new(std::cell::Cell::new(0.)),
            sort: SortCol::Name,
            desc: false,
            hist: Vec::new(),
            fwd: Vec::new(),
            edit: None,
            edit_error: None,
            checking: false,
            view: View::Details,
            search: None,
            jump: None,
            scroll: gpui_kit::component::VirtualListScrollHandle::new(),
            rev: 0,
            memo: Default::default(),
            lead: None,
            across: Rc::new(std::cell::Cell::new(1)),
            reveal: None,
        }
    }

    fn set_listing(&mut self, l: Option<Listing>) {
        self.listing = l;
        self.rev += 1;
    }

    /// This side's path separator.
    fn sep(&self) -> char {
        if self.place.is_remote() { '/' } else { std::path::MAIN_SEPARATOR }
    }

    /// An item's folder below the open one ("" in it) and its own name.
    fn split<'a>(&self, name: &'a str) -> (&'a str, &'a str) {
        name.rsplit_once(self.sep()).unwrap_or(("", name))
    }

    /// Items by the folder they are in, full paths.
    fn by_folder(&self, names: &[String]) -> Vec<(String, Vec<String>)> {
        let mut out: Vec<(String, Vec<String>)> = Vec::new();
        for n in names {
            let (dir, name) = self.split(n);
            let dir = if dir.is_empty() { self.path.clone() } else { self.place.join(&self.path, dir) };
            match out.iter_mut().find(|(d, _)| *d == dir) {
                Some((_, v)) => v.push(name.to_string()),
                None => out.push((dir, vec![name.to_string()])),
            }
        }
        out
    }

    /// What an action is about: the items selected that are shown now (a
    /// search still answering may have taken one off the list), each once
    /// (not what is inside a folder that is selected too).
    fn picked(&self) -> Vec<String> {
        outermost(self.shown_rows().rows.iter().filter(|r| self.selected.contains(&r.name)).map(|r| r.name.clone()).collect(), self.sep())
    }

    fn searching(&self) -> bool {
        self.search.as_ref().is_some_and(|s| !s.text.trim().is_empty())
    }

    /// What the pane shows: folders first, then by the pane's sort (a header
    /// click), the parts of copies under way hidden; searching, what fits,
    /// best first. Made once for each change.
    fn shown_rows(&self) -> Rc<Shown> {
        let key = (self.rev, self.sort, self.desc);
        if let Some((k, v)) = self.memo.borrow().as_ref() {
            if *k == key {
                return v.clone();
            }
        }
        let entries = self.listing.iter().flat_map(|l| &l.entries).filter(|e| !e.name.ends_with(".spm-part"));
        let shown = match self.search.as_ref().filter(|s| !s.text.trim().is_empty()) {
            None => {
                let mut rows: Vec<Entry> = entries.cloned().collect();
                sort_rows(&mut rows, self.sort, self.desc);
                Shown { here: rows.len(), rows }
            }
            Some(s) => {
                let q = Query::new(&s.text);
                let mut here: Vec<(find::Rank, Entry)> = entries.filter_map(|e| q.rank(&e.name).map(|r| (r, e.clone()))).collect();
                let mut below: Vec<(find::Rank, Entry)> = s.found.iter().map(|f| (f.rank, f.entry.clone())).collect();
                let mut rows = Vec::new();
                let mut n = 0;
                for (k, part) in [&mut here, &mut below].into_iter().enumerate() {
                    let mut part: Vec<Entry> = if s.by_fit {
                        part.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| natural_cmp(&a.1.name, &b.1.name)));
                        part.drain(..).map(|(_, e)| e).collect()
                    } else {
                        let mut v: Vec<Entry> = part.drain(..).map(|(_, e)| e).collect();
                        sort_rows(&mut v, self.sort, self.desc);
                        v
                    };
                    rows.append(&mut part);
                    if k == 0 {
                        n = rows.len();
                    }
                }
                Shown { rows, here: n }
            }
        };
        let shown = Rc::new(shown);
        *self.memo.borrow_mut() = Some((key, shown.clone()));
        shown
    }

    /// The list's lines and their heights. `arriving`: copies coming in.
    fn lines(&self, arriving: usize) -> (Vec<Line>, Vec<f32>) {
        let (mut out, mut h) = (Vec::new(), Vec::new());
        let mut push = |l: Line, height: f32| {
            out.push(l);
            h.push(height);
        };
        if self.new_folder.is_some() {
            push(Line::NewFolder, 40.);
        }
        if self.loading && self.listing.is_none() {
            (0..5).for_each(|i| push(Line::Skeleton(i), ROW_H));
            return (out, h);
        }
        let shown = self.shown_rows();
        let across = self.across.get().max(1);
        let searching = self.searching();
        let mut part = |range: Range<usize>, found: bool, title: Option<&'static str>| {
            if range.is_empty() {
                return;
            }
            if let Some(t) = title {
                push(Line::Heading(t), 30.);
            }
            let mut i = range.start;
            while i < range.end {
                let to = (i + across).min(range.end);
                push(Line::Items(i..to), self.view.item_h(found));
                i = to;
            }
        };
        part(0..shown.here, false, searching.then(|| t!("In this folder")));
        part(shown.here..shown.rows.len(), true, Some(t!("In subfolders")));
        let mut i = 0;
        while i < arriving {
            let to = (i + across).min(arriving);
            push(Line::Arriving(i..to), self.view.item_h(false));
            i = to;
        }
        (out, h)
    }

    /// May change things here (nothing while a folder loads).
    fn writable(&self) -> bool {
        self.listing.as_ref().is_some_and(|l| self.admin || l.writable)
    }

    /// A folder's listing from the last CACHE_FOR.
    fn cached(&self, path: &str) -> Option<Listing> {
        self.seen.get(path).filter(|(_, at)| at.elapsed() < CACHE_FOR).map(|(l, _)| l.clone())
    }

    /// Which of Size, Modified and Owner fit beside a Name of NAME_MIN:
    /// Owner goes first, then Size, then Modified.
    fn shown(&self) -> [bool; 3] {
        // Owner: a Linux server's account names; a Windows server's OpenSSH
        // gives none (only made-up POSIX ids).
        let owners = matches!(&self.place, Place::Remote(i) if !crate::remote::is_windows(i));
        let mut on = [true, true, owners];
        let w = self.width.get();
        if w <= 0. {
            return on;
        }
        let inner = w - 2. * PANE_PX;
        for drop in [2, 0, 1] {
            let need = NAME_MIN + (0..3).filter(|&i| on[i]).map(|i| self.cols[i] + COL_GAP).sum::<f32>();
            if need <= inner {
                break;
            }
            on[drop] = false;
        }
        on
    }

    /// Select one item and bring it into view.
    fn pick(&mut self, name: String) {
        self.reveal = Some(name.clone());
        self.selected = [name].into();
        (self.anchor, self.lead) = (None, None);
    }

    fn label(&self) -> String {
        match &self.place {
            Place::Local => t!("This computer").into(),
            Place::Remote(i) => i.name.clone(),
        }
    }
}

pub struct FilesPage {
    panes: [Pane; 2],
    /// This computer is the open instance: one pane (the first) only.
    single: bool,
    drag_over: Option<usize>,
    /// How many items the drag carries.
    drag_count: usize,
    transfers: Entity<Transfers>,
    /// The left pane's share of the width; the splitter is being dragged.
    split: f32,
    splitting: bool,
    /// The short note at the bottom ("Location copied"), and since when.
    toast: Option<(String, std::time::Instant)>,
    /// A typed path opened: the keyboard back to its pane.
    refocus: Option<(usize, FocusHandle)>,
    /// Screens: the path field open on a side, a path typed in it
    /// (SPM_DEBUG_FILES_EDIT=<side>[:<typed path>]).
    debug_edit: Option<(usize, String)>,
    #[cfg(debug_assertions)]
    debug_search: Option<String>,
    _subs: Vec<Subscription>,
    _tasks: Vec<Task<()>>,
}

impl FilesPage {
    /// `remote`: the open instance (else this computer on both sides).
    pub fn new(remote: Option<crate::remote::Instance>, cx: &mut Context<Self>) -> Self {
        let transfers = transfers::get(cx);
        let subs = vec![cx.subscribe(&transfers, |this: &mut Self, _, e: &transfers::Changed, cx| {
            for side in 0..2 {
                let (key, path) = (this.panes[side].place.key(), this.panes[side].path.clone());
                if e.0.iter().any(|(k, d)| *k == key && *d == path) {
                    this.load(side, path.clone(), None, cx);
                }
            }
        }), cx.observe(&transfers, |_, _, cx| cx.notify())];
        let single = remote.is_none();
        let right = remote.map(Place::Remote).unwrap_or(Place::Local);
        let mut me = FilesPage { panes: [Pane::new(Place::Local, cx), Pane::new(right, cx)], single, drag_over: None, drag_count: 0, transfers, split: 0.5, splitting: false, toast: None, refocus: None, debug_edit: None, #[cfg(debug_assertions)] debug_search: std::env::var("SPM_DEBUG_FILES_SEARCH").ok().or(std::env::var("SPM_DEBUG_FILES_TYPE").ok().map(|_| String::new())), _subs: subs, _tasks: Vec::new() };
        let saved = crate::manager::session::load();
        me.split = saved.files_split.unwrap_or(0.5).clamp(0.1, 0.9);
        if let Some(c) = saved.files_cols {
            for side in 0..2 {
                me.panes[side].cols = c[side].map(|w| w.clamp(48., 320.));
            }
        }
        for side in 0..2 {
            me.panes[side].view = View::of(saved.files_views.unwrap_or_default()[side]);
        }
        // Screens: the views (SPM_DEBUG_FILES_VIEW=<left><right>, each 0 to 2).
        #[cfg(debug_assertions)]
        if let Ok(v) = std::env::var("SPM_DEBUG_FILES_VIEW") {
            for (side, c) in v.bytes().take(2).enumerate() {
                me.panes[side].view = View::of(c.saturating_sub(b'0'));
            }
        }
        // Screens: a split (SPM_DEBUG_FILES_SPLIT=0.3).
        #[cfg(debug_assertions)]
        if let Some(r) = std::env::var("SPM_DEBUG_FILES_SPLIT").ok().and_then(|v| v.parse::<f32>().ok()) {
            me.split = r.clamp(0.1, 0.9);
        }
        for side in 0..2 {
            // Click tests: where each side starts (SPM_DEBUG_FILES_START=<left>|<right>).
            #[cfg(debug_assertions)]
            let start = std::env::var("SPM_DEBUG_FILES_START").ok().and_then(|v| v.split('|').nth(side).map(String::from)).unwrap_or_default();
            #[cfg(not(debug_assertions))]
            let start = String::new();
            // Else the folder last open on that side's computer.
            let start = if start.is_empty() { saved.files_dirs.get(&me.panes[side].place.key()).cloned().unwrap_or_default() } else { start };
            if single && side == 1 {
                continue;
            }
            me.load(side, start, None, cx);
        }
        #[cfg(debug_assertions)]
        me.debug_state(cx);
        me
    }

    /// Screens: a selection and a state (SPM_DEBUG_FILES_SELECT=1:a+b and
    /// SPM_DEBUG_FILES_STATE=drag|copying|ask|delete).
    #[cfg(debug_assertions)]
    fn debug_state(&mut self, cx: &mut Context<Self>) {
        // Screens: a sort (SPM_DEBUG_FILES_SORT=<side>:<name|size|modified|owner>:<asc|desc>, several joined with ";").
        if let Ok(v) = std::env::var("SPM_DEBUG_FILES_SORT") {
            for part in v.split(';') {
                let f: Vec<&str> = part.split(':').collect();
                if let [side, col, dir] = f[..] {
                    let side: usize = side.parse().unwrap_or(0usize).min(1);
                    self.panes[side].sort = match col {
                        "size" => SortCol::Size,
                        "modified" => SortCol::Modified,
                        "owner" => SortCol::Owner,
                        _ => SortCol::Name,
                    };
                    self.panes[side].desc = dir == "desc";
                }
            }
        }
        if let Ok(v) = std::env::var("SPM_DEBUG_FILES_EDIT") {
            let (side, typed) = v.split_once(':').unwrap_or((v.as_str(), ""));
            self.debug_edit = Some((side.parse().unwrap_or(0usize).min(1), typed.to_string()));
        }
        if let Ok(sel) = std::env::var("SPM_DEBUG_FILES_SELECT") {
            for part in sel.split(';') {
                if let Some((side, names)) = part.split_once(':') {
                    let side: usize = side.parse().unwrap_or(0).min(1);
                    self.panes[side].selected = names.split('+').map(String::from).collect();
                }
            }
        }
        match std::env::var("SPM_DEBUG_FILES_STATE").as_deref() {
            Ok("drag") => self.drag_over = Some(1),
            Ok("copying") => {
                let to = self.panes[1].place.clone();
                self.transfers.update(cx, |t, cx| t.debug_fill(to, cx));
            }
            Ok("ask") => cx.defer(transfers::debug_ask),
            Ok("delete") => {
                let task = cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(std::time::Duration::from_secs(4)).await;
                    this.update(cx, |p, cx| p.confirm_delete(1, cx)).ok();
                });
                self._tasks.push(task);
            }
            _ => {}
        }
    }

    /// Run `op` on a side's connection (made when there is none), then
    /// `then` here.
    fn run<T: Send + 'static>(
        &mut self,
        side: usize,
        op: impl FnOnce(&mut dyn Fs) -> Result<T, String> + Send + 'static,
        then: impl FnOnce(&mut Self, Result<T, String>, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        self.run_held(side, None, op, then, cx);
    }

    /// [`Self::run`], `hold` later (the click test's slow listing).
    fn run_held<T: Send + 'static>(
        &mut self,
        side: usize,
        hold: Option<std::time::Duration>,
        op: impl FnOnce(&mut dyn Fs) -> Result<T, String> + Send + 'static,
        then: impl FnOnce(&mut Self, Result<T, String>, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        use std::sync::atomic::Ordering::SeqCst;
        let p = &self.panes[side];
        let (conn, place, admin, waiting) = (p.conn.clone(), p.place.clone(), p.admin, p.waiting.clone());
        waiting.fetch_add(1, SeqCst);
        let task = cx.spawn(async move |this, cx| {
            let r = cx
                .background_executor()
                .spawn(async move {
                    if let Some(d) = hold {
                        std::thread::sleep(d);
                    }
                    let g = conn.lock();
                    waiting.fetch_sub(1, SeqCst);
                    let mut g = g.map_err(|_| t!("The connection is busy.").to_string())?;
                    if g.is_none() {
                        *g = Some(fs::open(&place, admin)?);
                    }
                    let f = g.as_mut().expect("opened");
                    let r = op(f.as_mut());
                    if let Err(e) = &r {
                        if f.broken(e) {
                            *g = None;
                        }
                    }
                    r
                })
                .await;
            this.update(cx, |p, cx| {
                then(p, r, cx);
                cx.notify();
            })
            .ok();
        });
        self._tasks.push(task);
    }

    /// Shown again after another instance was open: both sides are listed
    /// again behind what shows.
    pub fn reshow(&mut self, cx: &mut Context<Self>) {
        for side in 0..2 {
            if !self.panes[side].loading {
                self.reload(side, cx);
            }
        }
    }

    /// List `path` (empty: home), and pick `select` in it. Another folder
    /// shows in the path bar at once: its listing from the last CACHE_FOR
    /// with it, else the skeleton rows until it comes. The newest request
    /// wins (`seq`); one that fails goes back to the folder last loaded,
    /// the reason under the bar.
    fn load(&mut self, side: usize, path: String, select: Option<String>, cx: &mut Context<Self>) {
        let pane = &mut self.panes[side];
        if pane.admin && !(path.starts_with(&pane.admin_root) && !path.is_empty()) {
            pane.admin = false;
            pane.conn = Arc::new(Mutex::new(None));
        }
        pane.seq += 1;
        let seq = pane.seq;
        pane.loading = true;
        pane.error = None;
        // Reading ahead stops: this request goes first.
        pane.ahead.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let here = pane.listing.as_ref().is_some_and(|l| l.path == path);
        if !here && !path.is_empty() {
            if let Some(l) = pane.listing.take() {
                pane.back = Some(l);
            }
            pane.selected.clear();
            pane.anchor = None;
            pane.lead = None;
            pane.rename = None;
            pane.search = None;
            pane.jump = None;
            pane.path = path.clone();
            pane.scroll.set_offset(point(px(0.), px(0.)));
            let l = pane.cached(&path);
            pane.set_listing(l);
            if let (Some(s), true) = (&select, pane.listing.is_some()) {
                pane.pick(s.clone());
            }
        } else if here && pane.searching() {
            self.search_below(side, cx);
        }
        let pane = &mut self.panes[side];
        let asked = path.clone();
        let first = pane.shortcuts.is_empty();
        crate::timing::mark(&format!("files-nav side={side} path={path}"));
        let t0 = std::time::Instant::now();
        let conns0 = fs::CONNECTIONS.load(std::sync::atomic::Ordering::Relaxed);
        self.run_held(
            side,
            debug_hold(),
            move |f| {
                let c0 = f.counters();
                let path = if path.is_empty() { f.home() } else { path };
                let shortcuts = if first { f.shortcuts() } else { Vec::new() };
                let t = std::time::Instant::now();
                let l = f.list(&path);
                let c1 = f.counters();
                Ok((l, shortcuts, [c1[0] - c0[0], c1[1] - c0[1], c1[2] - c0[2], t.elapsed().as_micros() as u64, t0.elapsed().as_micros() as u64]))
            },
            move |this, r: Result<(Result<Listing, String>, Vec<Shortcut>, [u64; 5]), String>, cx| {
                let r = r.and_then(|(l, s, c)| {
                    let conns = fs::CONNECTIONS.load(std::sync::atomic::Ordering::Relaxed) - conns0;
                    crate::timing::mark(&format!("files-listed side={side} ok={} n={} took_ms={} list_ms={} done_ms={} rtts={} bytes_in={} bytes_out={} conns={conns} current={}", l.is_ok(), l.as_ref().map(|l| l.entries.len()).unwrap_or(0), t0.elapsed().as_millis(), c[3] / 1000, c[4] / 1000, c[0], c[1], c[2], this.panes[side].seq == seq));
                    l.map(|l| (l, s))
                });
                let pane = &mut this.panes[side];
                if pane.seq != seq {
                    // A newer request: this one is dropped (kept to show
                    // at once if its folder is opened again).
                    if let Ok((l, _)) = r {
                        pane.seen.insert(l.path.clone(), (l, std::time::Instant::now()));
                    }
                    return;
                }
                pane.loading = false;
                match r {
                    Ok((l, shortcuts)) => {
                        let first = !shortcuts.is_empty();
                        if first {
                            pane.shortcuts = shortcuts;
                        }
                        if !pane.path.is_empty() && pane.path != l.path {
                            pane.selected.clear();
                            pane.anchor = None;
                            pane.rename = None;
                        }
                        pane.back = None;
                        pane.path = l.path.clone();
                        crate::manager::session::set_files_dir(&pane.place.key(), &l.path);
                        let names: BTreeSet<String> = l.entries.iter().map(|e| e.name.clone()).collect();
                        let sep = pane.sep();
                        // (What was found below it is not in this listing.)
                        pane.selected.retain(|n| names.contains(n) || n.contains(sep));
                        if let Some(s) = select.filter(|s| names.contains(s) || s.contains(sep)) {
                            pane.pick(s);
                        }
                        let now = std::time::Instant::now();
                        pane.seen.insert(l.path.clone(), (l.clone(), now));
                        if !asked.is_empty() && asked != l.path {
                            pane.seen.insert(asked, (l.clone(), now));
                        }
                        pane.stale = None;
                        pane.updated_at = Some(chrono::Local::now().format("%H:%M").to_string());
                        // Read ahead: on opening, the place buttons' folders
                        // and the folders above; every time, the folders in it.
                        let mut ahead: Vec<String> = Vec::new();
                        if first {
                            ahead.extend(pane.shortcuts.iter().map(|(_, _, p)| p.clone()));
                            ahead.extend(pane.place.crumbs(&l.path).into_iter().map(|(_, p)| p).filter(|p| *p != l.path));
                        }
                        ahead.extend(l.entries.iter().filter(|e| e.dir && !e.name.ends_with(".spm-part")).take(AHEAD_MAX).map(|e| pane.place.join(&l.path, &e.name)));
                        pane.set_listing(Some(l));
                        this.read_ahead(side, ahead, cx);
                    }
                    // The folder shown, listed again, and no other one
                    // asked: it stays, said softly to be stale.
                    Err(e) if pane.back.is_none() && pane.listing.as_ref().is_some_and(|l| l.path == asked) => pane.stale = Some(e),
                    // Back to the folder last loaded; the reason under the bar.
                    Err(e) => {
                        pane.seen.remove(&asked);
                        if let Some(l) = pane.back.take() {
                            pane.path = l.path.clone();
                            pane.set_listing(Some(l));
                            // Back where it was: the step there is not one.
                            if pane.hist.last() == Some(&pane.path) {
                                pane.hist.pop();
                            }
                        } else {
                            pane.set_listing(None);
                        }
                        pane.error = Some(e);
                    }
                }
                cx.notify();
            },
            cx,
        );
        cx.notify();
    }

    /// Read these folders' listings into the cache behind the page, one at
    /// a time over the side's connection (never a new one), giving way to
    /// the page's own requests; a navigation stops it. Folders cached in
    /// the last CACHE_FOR are skipped.
    fn read_ahead(&mut self, side: usize, paths: Vec<String>, cx: &mut Context<Self>) {
        use std::sync::atomic::Ordering::SeqCst;
        // Click tests: every folder opened uncached (the skeleton rows).
        if cfg!(debug_assertions) && std::env::var_os("SPM_DEBUG_FILES_NO_AHEAD").is_some() {
            return;
        }
        let pane = &self.panes[side];
        let mut todo: Vec<String> = Vec::new();
        for p in paths {
            if pane.cached(&p).is_none() && !todo.contains(&p) {
                todo.push(p);
            }
        }
        todo.truncate(AHEAD_MAX + 8);
        if todo.is_empty() {
            return;
        }
        let round = pane.ahead.fetch_add(1, SeqCst) + 1;
        let (conn, waiting, ahead) = (pane.conn.clone(), pane.waiting.clone(), pane.ahead.clone());
        let task = cx.spawn(async move |this, cx| {
            let t0 = std::time::Instant::now();
            let (mut n, mut tot) = (0usize, [0u64; 3]);
            let mut i = 0;
            while i < todo.len() {
                if ahead.load(SeqCst) != round {
                    break;
                }
                let (conn, waiting, ahead2, path) = (conn.clone(), waiting.clone(), ahead.clone(), todo[i].clone());
                let r = cx
                    .background_executor()
                    .spawn(async move {
                        // The page's own request goes first.
                        if waiting.load(SeqCst) > 0 || ahead2.load(SeqCst) != round {
                            return None;
                        }
                        let mut g = conn.lock().ok()?;
                        if ahead2.load(SeqCst) != round {
                            return None;
                        }
                        let f = g.as_mut()?;
                        let c0 = f.counters();
                        let l = f.list(&path);
                        let c1 = f.counters();
                        Some((l, [c1[0] - c0[0], c1[1] - c0[1], c1[2] - c0[2]]))
                    })
                    .await;
                let Some((l, c)) = r else {
                    if ahead.load(SeqCst) != round {
                        break;
                    }
                    cx.background_executor().timer(std::time::Duration::from_millis(30)).await;
                    continue;
                };
                n += 1;
                for k in 0..3 {
                    tot[k] += c[k];
                }
                if let Ok(l) = l {
                    let stop = this
                        .update(cx, |p, _| {
                            let pane = &mut p.panes[side];
                            pane.seen.insert(l.path.clone(), (l, std::time::Instant::now()));
                            pane.ahead.load(SeqCst) != round
                        })
                        .unwrap_or(true);
                    if stop {
                        break;
                    }
                }
                i += 1;
            }
            crate::timing::mark(&format!("files-ahead side={side} folders={n} of={} took_ms={} rtts={} bytes_in={} bytes_out={}", todo.len(), t0.elapsed().as_millis(), tot[0], tot[1], tot[2]));
        });
        self._tasks.push(task);
    }

    fn reload(&mut self, side: usize, cx: &mut Context<Self>) {
        let path = self.panes[side].path.clone();
        self.load(side, path, None, cx);
    }

    fn open_dir(&mut self, side: usize, name: &str, cx: &mut Context<Self>) {
        let p = &self.panes[side];
        let path = p.place.join(&p.path, name);
        self.go(side, path, None, cx);
    }

    /// Open another folder as a step Back can undo (a folder opened, a
    /// crumb, a chip, Up, a typed path); Forward's steps are dropped.
    fn go(&mut self, side: usize, path: String, select: Option<String>, cx: &mut Context<Self>) {
        let pane = &mut self.panes[side];
        if !pane.path.is_empty() && pane.path != path {
            if pane.hist.last() != Some(&pane.path) {
                pane.hist.push(pane.path.clone());
            }
            pane.fwd.clear();
        }
        self.cancel_edit(side, cx);
        self.load(side, path, select, cx);
    }

    fn go_back(&mut self, side: usize, cx: &mut Context<Self>) {
        let pane = &mut self.panes[side];
        let Some(to) = pane.hist.pop() else { return };
        if !pane.path.is_empty() {
            pane.fwd.push(pane.path.clone());
        }
        let from = Self::name_in(&pane.path, &to);
        self.cancel_edit(side, cx);
        self.load(side, to, from, cx);
    }

    fn go_forward(&mut self, side: usize, cx: &mut Context<Self>) {
        let pane = &mut self.panes[side];
        let Some(to) = pane.fwd.pop() else { return };
        if !pane.path.is_empty() {
            pane.hist.push(pane.path.clone());
        }
        self.cancel_edit(side, cx);
        self.load(side, to, None, cx);
    }

    /// Back to a folder above: the one it came from is picked there.
    fn name_in(from: &str, to: &str) -> Option<String> {
        let rest = from.strip_prefix(to)?.trim_start_matches(['/', '\\']);
        rest.split(['/', '\\']).next().filter(|n| !n.is_empty()).map(String::from)
    }

    fn up(&mut self, side: usize, cx: &mut Context<Self>) {
        let p = &self.panes[side];
        if let Some(up) = p.place.parent(&p.path) {
            let from = p.path.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().map(String::from);
            self.go(side, up, from, cx);
        }
    }

    /// The path bar as a text field with the full path, all of it picked.
    fn start_edit(&mut self, side: usize, window: &mut Window, cx: &mut Context<Self>) {
        let p = &self.panes[side];
        if p.edit.is_some() || p.path.is_empty() {
            return;
        }
        let windows = matches!(&p.place, Place::Remote(i) if crate::remote::is_windows(i));
        let text = os_path(&p.path, windows);
        let input = cx.new(|cx| InputState::new(window, cx).default_value(text));
        let sub = cx.subscribe_in(&input, window, move |this: &mut Self, input, e: &InputEvent, window, cx| match e {
            InputEvent::PressEnter { .. } => {
                let typed = input.read(cx).value().to_string();
                this.submit_edit(side, typed, window, cx);
            }
            InputEvent::Change => {
                if this.panes[side].edit_error.take().is_some() {
                    cx.notify();
                }
            }
            // Clicked away: the bar again (not while the path is checked).
            InputEvent::Blur if !this.panes[side].checking => this.cancel_edit(side, cx),
            _ => {}
        });
        input.update(cx, |s, cx| {
            s.focus(window, cx);
            s.select_all(window, cx);
        });
        self._subs.push(sub);
        let pane = &mut self.panes[side];
        pane.edit = Some(input);
        pane.edit_error = None;
        cx.notify();
    }

    fn cancel_edit(&mut self, side: usize, cx: &mut Context<Self>) {
        let pane = &mut self.panes[side];
        if pane.edit.take().is_some() || pane.edit_error.take().is_some() {
            pane.checking = false;
            cx.notify();
        }
    }

    /// Enter in the path field: the typed folder is listed (on the server,
    /// for a server) before the pane goes there; one that is not there or
    /// may not be read keeps the field and the folder, the reason under it.
    fn submit_edit(&mut self, side: usize, typed: String, window: &mut Window, cx: &mut Context<Self>) {
        let p = &mut self.panes[side];
        if p.checking {
            return;
        }
        let server = match &p.place {
            Place::Local => None,
            Place::Remote(i) => Some(crate::remote::is_windows(i)),
        };
        let cur = p.path.clone();
        p.checking = true;
        p.edit_error = None;
        let focus = p.focus.clone();
        cx.notify();
        let _ = window;
        self.run(
            side,
            move |f| {
                let home = f.home();
                let path = fs::typed_path(&typed, &cur, &home, server)?;
                let l = f.list(&path)?;
                Ok(l)
            },
            move |this, r, cx| {
                let pane = &mut this.panes[side];
                pane.checking = false;
                if pane.edit.is_none() {
                    // Cancelled while it was checked.
                    return;
                }
                match r {
                    Ok(l) => {
                        let path = l.path.clone();
                        pane.seen.insert(path.clone(), (l, std::time::Instant::now()));
                        this.go(side, path, None, cx);
                        this.refocus = Some((side, focus));
                    }
                    Err(e) => pane.edit_error = Some(e),
                }
            },
            cx,
        );
    }

    /// The second press of a double click on a folder opens it, at once:
    /// the click itself is lost when the pointer moves more than GPUI's 2 px
    /// drag threshold between press and release (rows are drag sources),
    /// which a real hand often does.
    fn press_row(&mut self, side: usize, i: usize, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !opens_on_press(e.click_count, e.modifiers) {
            return;
        }
        let Some(row) = self.panes[side].shown_rows().rows.get(i).cloned() else { return };
        if row.dir || self.panes[side].split(&row.name).0 != "" {
            window.focus(&self.panes[side].focus, cx);
            self.open_item(side, &row, cx);
            cx.stop_propagation();
        }
    }

    /// Open an item: a folder; a file found below the folder opens the
    /// folder it is in, the file selected.
    fn open_item(&mut self, side: usize, row: &Entry, cx: &mut Context<Self>) {
        if row.dir {
            return self.open_dir(side, &row.name, cx);
        }
        let p = &self.panes[side];
        let (dir, name) = p.split(&row.name);
        if !dir.is_empty() {
            let (path, name) = (p.place.join(&p.path, dir), name.to_string());
            self.go(side, path, Some(name), cx);
        }
    }

    /// A row clicked: select it (Ctrl adds, Shift a range); twice opens a folder.
    fn click_row(&mut self, side: usize, i: usize, e: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.panes[side].shown_rows();
        let Some(row) = shown.rows.get(i) else { return };
        self.panes[1 - side].jump = None;
        let pane = &mut self.panes[side];
        pane.jump = None;
        window.focus(&pane.focus, cx);
        if e.click_count() >= 2 {
            // Opened on the second press already (press_row): a hand that
            // moves a little between down and up starts a drag, and the
            // click then never comes.
            return;
        }
        let m = e.modifiers();
        if m.shift {
            let a = pane.anchor.unwrap_or(i).min(shown.rows.len() - 1);
            let (lo, hi) = (a.min(i), a.max(i));
            pane.selected = shown.rows[lo..=hi].iter().map(|r| r.name.clone()).collect();
        } else if m.control || m.platform {
            if !pane.selected.remove(&row.name) {
                pane.selected.insert(row.name.clone());
            }
            pane.anchor = Some(i);
        } else {
            pane.selected = [row.name.clone()].into();
            pane.anchor = Some(i);
        }
        pane.lead = Some(i);
        cx.notify();
    }

    /// The arrow keys: the selection moves by `step` items (Shift: grows).
    fn move_by(&mut self, side: usize, step: isize, extend: bool, cx: &mut Context<Self>) {
        let pane = &mut self.panes[side];
        let shown = pane.shown_rows();
        let n = shown.rows.len();
        if n == 0 {
            return;
        }
        let now = pane.lead.filter(|i| *i < n).or_else(|| shown.rows.iter().position(|r| pane.selected.contains(&r.name)));
        let to = match now {
            None => if step > 0 { 0 } else { n - 1 },
            Some(i) => {
                let t = i as isize + step;
                // Up or down past the last line: the same item stays.
                if t < 0 || t >= n as isize { if step.unsigned_abs() > 1 && step.unsigned_abs() < n { if t < 0 { i } else { n - 1 } } else if t < 0 { 0 } else { n - 1 } } else { t as usize }
            }
        };
        self.select_at(side, to, extend, cx);
    }

    fn select_at(&mut self, side: usize, i: usize, extend: bool, cx: &mut Context<Self>) {
        let pane = &mut self.panes[side];
        let shown = pane.shown_rows();
        let Some(row) = shown.rows.get(i) else { return };
        if extend {
            let a = pane.anchor.or(pane.lead).unwrap_or(i).min(shown.rows.len() - 1);
            pane.anchor = Some(a);
            pane.selected = shown.rows[a.min(i)..=a.max(i)].iter().map(|r| r.name.clone()).collect();
        } else {
            pane.selected = [row.name.clone()].into();
            pane.anchor = Some(i);
        }
        pane.lead = Some(i);
        pane.reveal = Some(row.name.clone());
        cx.notify();
    }

    /// A letter typed in the list (or one taken back): the item that fits
    /// best is selected; nothing that fits: the text is red, the selection
    /// stays. The list is not filtered.
    fn jump(&mut self, side: usize, text: String, cx: &mut Context<Self>) {
        self.panes[1 - side].jump = None;
        let pane = &mut self.panes[side];
        if text.is_empty() {
            pane.jump = None;
            cx.notify();
            return;
        }
        let best = Self::fits(pane, &text).first().copied();
        pane.jump = Some(Jump { text, at: std::time::Instant::now(), none: best.is_none() });
        if let Some(i) = best {
            self.select_at(side, i, false, cx);
        }
        cx.notify();
        self.jump_ends(side, cx);
    }

    /// The items a typed text fits, best first.
    fn fits(pane: &Pane, text: &str) -> Vec<usize> {
        let q = Query::one(text);
        let shown = pane.shown_rows();
        let mut v: Vec<(find::Rank, usize)> = shown.rows.iter().enumerate().filter_map(|(i, r)| q.rank(pane.split(&r.name).1).map(|k| ((k.0, 0, 0), i))).collect();
        v.sort();
        v.into_iter().map(|(_, i)| i).collect()
    }

    /// Up and Down while letters are kept: the item before or after that
    /// fits too.
    fn jump_next(&mut self, side: usize, back: bool, cx: &mut Context<Self>) {
        let pane = &mut self.panes[side];
        let Some(j) = pane.jump.as_mut() else { return };
        j.at = std::time::Instant::now();
        let text = j.text.clone();
        let v = Self::fits(pane, &text);
        if v.is_empty() {
            return;
        }
        let at = pane.lead.and_then(|l| v.iter().position(|i| *i == l)).unwrap_or(0);
        let to = v[(at + if back { v.len() - 1 } else { 1 }) % v.len()];
        self.select_at(side, to, false, cx);
        self.jump_ends(side, cx);
    }

    fn jump_ends(&mut self, side: usize, cx: &mut Context<Self>) {
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(JUMP_FOR).await;
            this.update(cx, |p, cx| {
                if p.panes[side].jump.as_ref().is_some_and(|j| j.at.elapsed() >= JUMP_FOR) {
                    p.panes[side].jump = None;
                    cx.notify();
                }
            })
            .ok();
        });
        self._tasks.push(task);
    }

    /// The path bar as the search field (Ctrl+F).
    fn start_search(&mut self, side: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_edit(side, cx);
        let pane = &mut self.panes[side];
        pane.jump = None;
        if let Some(s) = &pane.search {
            s.input.update(cx, |i, cx| {
                i.focus(window, cx);
                i.select_all(window, cx);
            });
            return;
        }
        if pane.path.is_empty() {
            return;
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Search this folder and its subfolders")));
        let sub = cx.subscribe_in(&input, window, move |this: &mut Self, input, e: &InputEvent, window, cx| match e {
            InputEvent::Change => {
                let text = input.read(cx).value().to_string();
                let pane = &mut this.panes[side];
                if let Some(s) = pane.search.as_mut().filter(|s| s.text != text) {
                    s.text = text;
                    s.by_fit = true;
                    pane.rev += 1;
                    pane.selected.clear();
                    (pane.anchor, pane.lead) = (None, None);
                    pane.scroll.set_offset(point(px(0.), px(0.)));
                    this.search_below(side, cx);
                    cx.notify();
                }
            }
            InputEvent::PressEnter { .. } => this.search_to_list(side, window, cx),
            _ => {}
        });
        input.update(cx, |s, cx| s.focus(window, cx));
        self._subs.push(sub);
        self.panes[side].search = Some(Search { input, text: String::new(), found: Vec::new(), running: false, more: false, error: None, stop: Default::default(), seq: 0, by_fit: true });
        cx.notify();
    }

    /// From the search field to what was found (Enter, Down).
    fn search_to_list(&mut self, side: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.panes[side].shown_rows().rows.is_empty() {
            window.focus(&self.panes[side].focus, cx);
            self.select_at(side, 0, false, cx);
        }
    }

    /// The path bar again, the whole folder in the list.
    fn end_search(&mut self, side: usize, window: &mut Window, cx: &mut Context<Self>) {
        let pane = &mut self.panes[side];
        if pane.search.take().is_some() {
            pane.rev += 1;
            let sep = pane.sep();
            pane.selected.retain(|n| !n.contains(sep));
            (pane.anchor, pane.lead) = (None, None);
            window.focus(&pane.focus, cx);
            cx.notify();
        }
    }

    /// Look below the folder for what is typed, in a thread of its own; a
    /// new letter (or leaving) stops the one before.
    fn search_below(&mut self, side: usize, cx: &mut Context<Self>) {
        use futures::StreamExt as _;
        let pane = &mut self.panes[side];
        let (place, admin, dir) = (pane.place.clone(), pane.admin, pane.path.clone());
        let Some(s) = pane.search.as_mut() else { return };
        s.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        s.stop = Default::default();
        s.seq += 1;
        // What fits still stays until the new search answers.
        let q = Query::new(&s.text);
        s.found.retain_mut(|f| {
            let name = f.entry.name.rsplit(['/', std::path::MAIN_SEPARATOR]).next().unwrap_or_default();
            q.rank(name).map(|r| f.rank = r).is_some()
        });
        (s.more, s.error, s.running) = (false, None, q.goes_deep());
        pane.rev += 1;
        if !s.running {
            s.found.clear();
            return;
        }
        let (stop, seq, text) = (s.stop.clone(), s.seq, s.text.clone());
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let task = cx.spawn(async move |this, cx| {
            // The next letter may be coming.
            cx.background_executor().timer(std::time::Duration::from_millis(180)).await;
            if stop.load(std::sync::atomic::Ordering::Relaxed) {
                return;
            }
            std::thread::spawn(move || find::below(&place, admin, &dir, &text, stop, |n| tx.unbounded_send(n).is_ok()));
            let mut fresh = true;
            while let Some(news) = rx.next().await {
                let on = this.update(cx, |p, cx| {
                    let pane = &mut p.panes[side];
                    let Some(s) = pane.search.as_mut().filter(|s| s.seq == seq) else { return false };
                    if std::mem::take(&mut fresh) {
                        s.found.clear();
                    }
                    match news {
                        find::News::Found(f) => s.found.extend(f),
                        find::News::End { more, error } => (s.running, s.more, s.error) = (false, more, error),
                    }
                    pane.rev += 1;
                    cx.notify();
                    true
                });
                if !on.unwrap_or(false) {
                    break;
                }
            }
        });
        self._tasks.push(task);
    }

    /// Copy the names from one side into the other side's folder (or the
    /// clipboard's into this one).
    fn copy(&mut self, from: usize, names: Vec<String>, to: usize, cx: &mut Context<Self>) {
        if names.is_empty() {
            return;
        }
        if !self.panes[to].writable() {
            ui::show_error(t!("This folder is read only"), read_only_text(&self.panes[to]), cx);
            return;
        }
        let (f, t) = (&self.panes[from], &self.panes[to]);
        for (from_dir, names) in f.by_folder(&names) {
            let r = Request { from: f.place.clone(), from_admin: f.admin, from_dir, names, to: t.place.clone(), to_admin: t.admin, to_dir: t.path.clone() };
            self.transfers.update(cx, |q, cx| q.add(r, cx));
        }
    }

    fn clip_copy(&mut self, side: usize, cx: &mut Context<Self>) {
        let p = &self.panes[side];
        if p.picked().is_empty() {
            return;
        }
        cx.set_global(ClipSlot(Some(Clip { place: p.place.clone(), admin: p.admin, from: p.by_folder(&p.picked()), cut: false })));
        cx.notify();
    }

    /// Cut: Paste then moves the items (on the same computer; from one
    /// computer to another it copies and the originals stay).
    fn clip_cut(&mut self, side: usize, cx: &mut Context<Self>) {
        let p = &self.panes[side];
        if p.picked().is_empty() || !p.writable() {
            return;
        }
        cx.set_global(ClipSlot(Some(Clip { place: p.place.clone(), admin: p.admin, from: p.by_folder(&p.picked()), cut: true })));
        cx.notify();
    }

    /// Copy location: the item's full path, written the way its side's
    /// system writes paths (a Windows server's "/C:/Users/x" as
    /// "C:\\Users\\x"), to this computer's clipboard; a short note says so.
    fn copy_location(&mut self, side: usize, cx: &mut Context<Self>) {
        let p = &self.panes[side];
        let mut names = p.picked();
        names.sort();
        if names.is_empty() {
            return;
        }
        let windows = matches!(&p.place, Place::Remote(i) if crate::remote::is_windows(i));
        let paths: Vec<String> = names.iter().map(|n| os_path(&p.place.join(&p.path, n), windows)).collect();
        cx.write_to_clipboard(ClipboardItem::new_string(paths.join("\n")));
        let text = if paths.len() == 1 { t!("Location copied").to_string() } else { t!("{count} locations copied", count = paths.len()) };
        self.show_toast(text, cx);
    }

    fn show_toast(&mut self, text: String, cx: &mut Context<Self>) {
        self.toast = Some((text, std::time::Instant::now()));
        cx.notify();
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TOAST_FOR).await;
            this.update(cx, |p, cx| {
                if p.toast.as_ref().is_some_and(|(_, at)| at.elapsed() >= TOAST_FOR) {
                    p.toast = None;
                    cx.notify();
                }
            })
            .ok();
        });
        self._tasks.push(task);
    }

    fn clip_paste(&mut self, side: usize, cx: &mut Context<Self>) {
        let Some(c) = cx.try_global::<ClipSlot>().and_then(|c| c.0.clone()) else { return };
        let t = &self.panes[side];
        if !t.writable() {
            ui::show_error(t!("This folder is read only"), read_only_text(t), cx);
            return;
        }
        // A cut on the same computer and account: move by renaming.
        if c.cut && c.place.key() == t.place.key() && c.admin == t.admin {
            let (place, to_dir) = (t.place.clone(), t.path.clone());
            let from: Vec<(String, String)> = c.from.iter().filter(|(d, _)| *d != to_dir).flat_map(|(d, names)| names.iter().map(move |n| (d.clone(), n.clone()))).collect();
            if from.is_empty() {
                return;
            }
            let back = to_dir.clone();
            cx.set_global(ClipSlot(None));
            self.run(
                side,
                move |f| {
                    for (from_dir, n) in &from {
                        let (a, b) = (place.join(from_dir, n), place.join(&to_dir, n));
                        if f.meta(&b)?.is_some() {
                            return Err(t!("{name} is already in this folder.", name = n));
                        }
                        f.rename(&a, &b).map_err(|e| if e.contains("cross-device") || e.contains("os error 18") { t!("{name} is on another disk: use Copy and Paste, then delete the original.", name = n) } else { e })?;
                    }
                    Ok(())
                },
                move |this, r: Result<(), String>, cx| {
                    if let Err(e) = r {
                        ui::show_error(t!("Not moved"), e, cx);
                    }
                    this.load(side, back, None, cx);
                },
                cx,
            );
            return;
        }
        let (to, to_admin, to_dir) = (t.place.clone(), t.admin, t.path.clone());
        for (from_dir, names) in c.from {
            let r = Request { from: c.place.clone(), from_admin: c.admin, from_dir, names, to: to.clone(), to_admin, to_dir: to_dir.clone() };
            self.transfers.update(cx, |q, cx| q.add(r, cx));
        }
        if c.cut {
            self.toast = Some((t!("Copied: between two computers the originals stay").into(), std::time::Instant::now()));
        }
    }

    fn start_rename(&mut self, side: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.panes[side].selected.iter().next().cloned() else { return };
        if !self.panes[side].writable() {
            return;
        }
        let shown_name = self.panes[side].split(&name).1.to_string();
        self.panes[side].reveal = Some(name.clone());
        let input = cx.new(|cx| InputState::new(window, cx).default_value(shown_name.clone()));
        let sub = cx.subscribe_in(&input, window, move |this: &mut Self, input, e: &InputEvent, _, cx| match e {
            InputEvent::PressEnter { .. } => {
                let to = input.read(cx).value().trim().to_string();
                this.refocus = Some((side, this.panes[side].focus.clone()));
                this.finish_rename(side, to, cx);
            }
            InputEvent::Blur => {
                this.panes[side].rename = None;
                cx.notify();
            }
            _ => {}
        });
        input.update(cx, |s, cx| s.focus(window, cx));
        self._subs.push(sub);
        self.panes[side].rename = Some((name, input));
        cx.notify();
    }

    fn finish_rename(&mut self, side: usize, to: String, cx: &mut Context<Self>) {
        let Some((from, _)) = self.panes[side].rename.take() else { return };
        let p = &self.panes[side];
        let (dir, name) = p.split(&from);
        if to.is_empty() || to == name || to.contains(['/', '\\']) {
            cx.notify();
            return;
        }
        // Found below the folder: it stays in its own.
        let to = if dir.is_empty() { to } else { format!("{dir}{}{to}", p.sep()) };
        let (a, b) = (p.place.join(&p.path, &from), p.place.join(&p.path, &to));
        let path = p.path.clone();
        self.run(
            side,
            move |f| {
                if f.meta(&b)?.is_some() {
                    return Err(t!("{name} is already there.", name = to));
                }
                f.rename(&a, &b).map(|_| to)
            },
            move |this, r, cx| match r {
                Ok(to) => this.load(side, path, Some(to), cx),
                Err(e) => ui::show_error(t!("Not renamed"), e, cx),
            },
            cx,
        );
    }

    fn start_new_folder(&mut self, side: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.panes[side].writable() {
            return;
        }
        self.end_search(side, window, cx);
        self.panes[side].scroll.set_offset(point(px(0.), px(0.)));
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Folder name")));
        let sub = cx.subscribe_in(&input, window, move |this: &mut Self, input, e: &InputEvent, _, cx| {
            if let InputEvent::PressEnter { .. } = e {
                let name = input.read(cx).value().trim().to_string();
                this.refocus = Some((side, this.panes[side].focus.clone()));
                this.make_folder(side, name, cx);
            }
        });
        input.update(cx, |s, cx| s.focus(window, cx));
        self._subs.push(sub);
        self.panes[side].new_folder = Some(input);
        cx.notify();
    }

    fn make_folder(&mut self, side: usize, name: String, cx: &mut Context<Self>) {
        if name.is_empty() || name.contains(['/', '\\']) || name == "." || name == ".." {
            return;
        }
        self.panes[side].new_folder = None;
        let p = &self.panes[side];
        let (path, dir) = (p.place.join(&p.path, &name), p.path.clone());
        self.run(
            side,
            move |f| f.mkdir(&path).map(|_| name),
            move |this, r, cx| match r {
                Ok(name) => this.load(side, dir, Some(name), cx),
                Err(e) => ui::show_error(t!("No new folder"), e, cx),
            },
            cx,
        );
    }

    /// C7: what goes, asked first.
    fn confirm_delete(&mut self, side: usize, cx: &mut Context<Self>) {
        let p = &self.panes[side];
        if !p.writable() {
            return;
        }
        // The dialog's rows and the paths that go are the same list, made
        // now: whatever the selection or a search does meanwhile.
        let picked = p.picked();
        let rows: Vec<Entry> = p.shown_rows().rows.iter().filter(|r| picked.contains(&r.name)).cloned().collect();
        let paths: Vec<String> = rows.iter().map(|r| p.place.join(&p.path, &r.name)).collect();
        let n = rows.len();
        if n == 0 {
            return;
        }
        let title = match (n == 1, p.place.is_remote()) {
            (true, true) => t!("Delete {name} on {server}?", name = p.split(&rows[0].name).1, server = p.label()),
            (true, false) => t!("Delete {name} on this computer?", name = p.split(&rows[0].name).1),
            (false, true) => t!("Delete {count} items on {server}?", count = n, server = p.label()),
            (false, false) => t!("Delete {count} items on this computer?", count = n),
        };
        let note = if p.place.is_remote() { t!("The server has no recycle bin; they are gone for good.") } else { t!("They are deleted for good, not moved to the recycle bin.") };
        let me = cx.entity().downgrade();
        let body = cx.new(|_| DeleteBody { rows, note });
        let footer = cx.new(|_| DeleteFooter { me, side, paths });
        crate::modal::open(crate::modal::Modal { title: title.into(), body: body.into(), width: 520., icon: Some(Icon::empty().path("icons/trash.svg")), on_close: None }, cx);
        crate::modal::set_footer(footer.into(), cx);
    }

    /// `paths`: what the dialog named, nothing else.
    fn delete(&mut self, side: usize, paths: Vec<String>, cx: &mut Context<Self>) {
        let p = &self.panes[side];
        let dir = p.path.clone();
        crate::manager::strip::quiet(true, cx);
        self.run(
            side,
            move |f| {
                for path in &paths {
                    f.remove_tree(path)?;
                }
                Ok(())
            },
            move |this, r, cx| {
                crate::manager::strip::quiet(false, cx);
                if let Err(e) = r {
                    ui::show_error(t!("Not everything was deleted"), e, cx);
                }
                this.panes[side].selected.clear();
                this.load(side, dir, None, cx);
            },
            cx,
        );
    }

    /// C6: as administrator (sudo there; its password asked once).
    fn open_as_admin(&mut self, side: usize, cx: &mut Context<Self>) {
        let Place::Remote(inst) = self.panes[side].place.clone() else { return };
        let me = cx.entity().downgrade();
        let task = cx.spawn(async move |_, cx| {
            let i2 = inst.clone();
            let needs = cx.background_executor().spawn(async move { i2.user != "root" && crate::remote::sudo_needs_password(&i2) }).await;
            let go = move |cx: &mut App| {
                me.update(cx, |p, cx| {
                    let pane = &mut p.panes[side];
                    pane.admin = true;
                    pane.admin_root = pane.path.clone();
                    pane.conn = Arc::new(Mutex::new(None));
                    p.reload(side, cx);
                })
                .ok();
            };
            let _ = cx.update(|cx| if needs { crate::manager::remote_pages::ask_sudo_password(inst, Rc::new(go), cx) } else { go(cx) });
        });
        self._tasks.push(task);
    }

    fn key(&mut self, side: usize, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.panes[side].rename.is_some() || self.panes[side].new_folder.is_some() || self.panes[side].edit.is_some() {
            return;
        }
        let k = &e.keystroke;
        let ctrl = k.modifiers.control || k.modifiers.platform;
        // The search field's own keys are its own (its Escape and Down:
        // where it is drawn).
        if self.panes[side].search.as_ref().is_some_and(|s| s.input.read(cx).focus_handle(cx).is_focused(window)) {
            return;
        }
        let (view, across, shift) = (self.panes[side].view, self.panes[side].across.get().max(1) as isize, k.modifiers.shift);
        let typed = self.panes[side].jump.as_ref().map(|j| j.text.clone());
        let page = {
            let h = f32::from(self.panes[side].scroll.bounds().size.height);
            ((h / view.item_h(false)).floor().max(1.) as isize) * across
        };
        match k.key.as_str() {
            "c" if ctrl => self.clip_copy(side, cx),
            "x" if ctrl => self.clip_cut(side, cx),
            "v" if ctrl => self.clip_paste(side, cx),
            "a" if ctrl => {
                let names = self.panes[side].shown_rows().rows.iter().map(|r| r.name.clone()).collect();
                self.panes[side].selected = names;
                cx.notify();
            }
            "f" if ctrl => self.start_search(side, window, cx),
            "delete" => self.confirm_delete(side, cx),
            "f2" => self.start_rename(side, window, cx),
            "escape" if typed.is_some() => self.jump(side, String::new(), cx),
            "escape" if self.panes[side].search.is_some() => self.end_search(side, window, cx),
            "backspace" if typed.is_some() => {
                let mut t = typed.unwrap_or_default();
                t.pop();
                self.jump(side, t, cx);
            }
            "backspace" => self.up(side, cx),
            "up" if k.modifiers.alt => self.up(side, cx),
            "left" if k.modifiers.alt => self.go_back(side, cx),
            "right" if k.modifiers.alt => self.go_forward(side, cx),
            "up" if typed.is_some() => self.jump_next(side, true, cx),
            "down" if typed.is_some() => self.jump_next(side, false, cx),
            "up" => self.move_by(side, -across, shift, cx),
            "down" => self.move_by(side, across, shift, cx),
            "left" if view != View::Details => self.move_by(side, -1, shift, cx),
            "right" if view != View::Details => self.move_by(side, 1, shift, cx),
            "pageup" => self.move_by(side, -page, shift, cx),
            "pagedown" => self.move_by(side, page, shift, cx),
            "home" if !ctrl => self.select_at(side, 0, shift, cx),
            "end" if !ctrl => {
                let n = self.panes[side].shown_rows().rows.len();
                self.select_at(side, n.saturating_sub(1), shift, cx);
            }
            "l" if ctrl => {
                self.end_search(side, window, cx);
                self.start_edit(side, window, cx);
            }
            "enter" => {
                let p = &self.panes[side];
                if let Some(r) = p.shown_rows().rows.iter().find(|r| p.selected.len() == 1 && p.selected.contains(&r.name)).cloned() {
                    self.open_item(side, &r, cx);
                }
            }
            // Letters: to the item that fits.
            _ if !ctrl && !k.modifiers.alt && !k.modifiers.function => {
                let Some(c) = k.key_char.clone().filter(|c| !c.is_empty() && !c.chars().any(char::is_control)) else { return };
                let mut t = typed.unwrap_or_default();
                // A space only within a name.
                if t.is_empty() && c.trim().is_empty() {
                    return;
                }
                t.push_str(&c);
                self.jump(side, t, cx);
            }
            _ => return,
        }
        cx.stop_propagation();
    }
}

/// A column the Files rows sort by.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SortCol {
    Name,
    Size,
    Modified,
    Owner,
}

/// Folders first, always; then by `col` (backwards with `desc`), equal
/// ones by name. Name: natural order ("file2" before "file10"), case
/// ignored, hidden names (".env") after the others. Size: bytes. Modified:
/// time. Owner: the owner's name.
fn sort_rows(rows: &mut [Entry], col: SortCol, desc: bool) {
    use std::cmp::Ordering;
    let by_name = |a: &Entry, b: &Entry| a.name.starts_with('.').cmp(&b.name.starts_with('.')).then_with(|| natural_cmp(&a.name, &b.name));
    rows.sort_by(|a, b| {
        let key = match col {
            SortCol::Name => by_name(a, b),
            SortCol::Size => a.size.cmp(&b.size).then_with(|| by_name(a, b)),
            SortCol::Modified => a.mtime.cmp(&b.mtime).then_with(|| by_name(a, b)),
            SortCol::Owner => natural_cmp(&a.owner, &b.owner).then_with(|| by_name(a, b)),
        };
        b.dir.cmp(&a.dir).then(if desc { key.reverse() } else { key }).then(Ordering::Equal)
    });
}

/// Natural order, case ignored: runs of digits compare as numbers.
fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (a, b) = (a.to_lowercase(), b.to_lowercase());
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return a.cmp(&b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let mut n = String::new();
                while let Some(c) = x.peek().copied().filter(char::is_ascii_digit) {
                    n.push(c);
                    x.next();
                }
                let mut m = String::new();
                while let Some(d) = y.peek().copied().filter(char::is_ascii_digit) {
                    m.push(d);
                    y.next();
                }
                let (nt, mt) = (n.trim_start_matches('0'), m.trim_start_matches('0'));
                let o = nt.len().cmp(&mt.len()).then_with(|| nt.cmp(mt)).then_with(|| n.len().cmp(&m.len()));
                if o != Ordering::Equal {
                    return o;
                }
            }
            (Some(c), Some(d)) => {
                if c != d {
                    return c.cmp(&d);
                }
                x.next();
                y.next();
            }
        }
    }
}

/// Names without those that are inside another of them.
fn outermost(names: Vec<String>, sep: char) -> Vec<String> {
    names.iter().filter(|n| !names.iter().any(|o| n.strip_prefix(o.as_str()).is_some_and(|rest| rest.starts_with(sep)))).cloned().collect()
}

/// A press that opens a folder: the second of a double click, without
/// Shift or Ctrl (those change the selection).
fn opens_on_press(click_count: usize, m: Modifiers) -> bool {
    click_count == 2 && !m.shift && !m.control && !m.platform
}

fn read_only_text(p: &Pane) -> String {
    match p.listing.as_ref().map(|l| l.owner.clone()).filter(|o| !o.is_empty()) {
        Some(owner) => t!("This folder belongs to {owner}. You can view, but not change anything.", owner = owner),
        None => t!("This folder belongs to another account. You can view, but not change anything.").to_string(),
    }
}

fn folder_color() -> Hsla {
    rgb(0xd9a23a).into()
}

fn file_icon(dir: bool) -> Icon {
    if dir { Icon::empty().path("icons/folder-fill.svg") } else { Icon::new(IconName::File) }
}

/// An item's icon by its kind.
fn type_icon(name: &str, dir: bool) -> Icon {
    if dir {
        return file_icon(true);
    }
    let n = name.to_lowercase();
    let is = |ends: &[&str]| ends.iter().any(|e| n.ends_with(e));
    Icon::empty().path(if is(&[".png", ".jpg", ".jpeg", ".gif", ".svg", ".webp", ".bmp", ".ico", ".tif", ".tiff"]) {
        "icons/file-image.svg"
    } else if is(&[".gz", ".zst", ".zip", ".xz", ".bz2", ".7z", ".tar", ".tgz", ".rar", ".spmb", ".deb", ".rpm", ".msi", ".iso"]) {
        "icons/file-archive.svg"
    } else if is(&[".yml", ".yaml", ".json", ".toml", ".conf", ".ini", ".sh", ".ps1", ".bat", ".env", ".xml", ".html", ".js", ".ts", ".py", ".rs", ".sql", ".service"]) {
        "icons/file-code.svg"
    } else if is(&[".log", ".txt", ".md", ".pdf", ".csv", ".xlsx", ".xls", ".doc", ".docx", ".odt", ".ods"]) {
        "icons/file-text.svg"
    } else {
        return file_icon(false);
    })
}

/// "16 Nov 06:40" in this computer's time.
fn when(t: Option<i64>) -> String {
    use chrono::TimeZone as _;
    t.and_then(|t| chrono::Local.timestamp_opt(t, 0).single()).map(|d| d.format("%-d %b %H:%M").to_string()).unwrap_or_default()
}

fn shortcut_icon(name: &str) -> Icon {
    match name {
        "house" => Icon::empty().path("icons/house.svg"),
        "download" => Icon::empty().path("icons/download.svg"),
        "server" => Icon::empty().path("icons/server.svg"),
        "archive" => Icon::empty().path("icons/archive.svg"),
        "scroll-text" => Icon::empty().path("icons/scroll-text.svg"),
        _ => Icon::new(IconName::HardDrive),
    }
}

/// A narrow window: the panes stack.
fn narrow(window: &Window) -> bool {
    window.viewport_size().width < px(980.)
}

/// A row's cells in the columns that fit.
fn row_cols(shown: [bool; 3], w: [f32; 3], name: AnyElement, size: AnyElement, time: AnyElement, owner: Option<AnyElement>) -> Div {
    h_flex()
        .flex_1()
        .min_w_0()
        .gap(px(COL_GAP))
        .items_center()
        .child(div().flex_1().min_w_0().child(name))
        .when(shown[0], |r| r.child(div().w(px(w[0])).flex_shrink_0().flex().justify_end().overflow_hidden().child(size)))
        .when(shown[1], |r| r.child(div().w(px(w[1])).flex_shrink_0().flex().justify_end().overflow_hidden().child(time)))
        .when(shown[2], |r| r.child(div().w(px(w[2])).flex_shrink_0().pl(px(8.)).overflow_hidden().children(owner)))
}

/// The items' side padding in List and Grid: their hover box reaches a
/// little into the pane's own.
const CELL_PX: f32 = 8.;

impl FilesPage {
    fn set_view(&mut self, side: usize, v: View, cx: &mut Context<Self>) {
        let pane = &mut self.panes[side];
        if pane.view == v {
            return;
        }
        pane.view = v;
        // What is selected stays in view.
        pane.reveal = pane.selected.iter().next().cloned();
        pane.scroll.set_offset(point(px(0.), px(0.)));
        crate::manager::session::set_files_views([self.panes[0].view as u8, self.panes[1].view as u8]);
        cx.notify();
    }

    /// One line of a pane's list.
    fn line(&self, side: usize, line: &Line, arriving: &[(String, u64)], cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let p = &self.panes[side];
        let (shown, w) = (p.shown(), p.cols);
        match line {
            Line::NewFolder => {
                let Some(input) = &p.new_folder else { return div().into_any_element() };
                h_flex()
                    .w_full()
                    .h(px(40.))
                    .px(px(PANE_PX))
                    .gap(crate::ui::button_gap())
                    .items_center()
                    .child(file_icon(true).size_4().text_color(folder_color()))
                    .child(div().flex_1().child(Input::new(input)))
                    .child(crate::ui::probed(crate::ui::button(SharedString::from(format!("f-make-no-{side}"))).outline().label(t!("Cancel")).on_click(cx.listener(move |this, _, _, cx| {
                        this.panes[side].new_folder = None;
                        cx.notify();
                    }))))
                    .child(crate::ui::probed(crate::ui::button(SharedString::from(format!("f-make-{side}"))).primary().label(t!("Make")).on_click(cx.listener(move |this, _, _, cx| {
                        let name = this.panes[side].new_folder.as_ref().map(|i| i.read(cx).value().trim().to_string()).unwrap_or_default();
                        this.make_folder(side, name, cx);
                    }))))
                    .into_any_element()
            }
            Line::Skeleton(i) => h_flex()
                .w_full()
                .h(px(ROW_H))
                .px(px(PANE_PX))
                .gap_3()
                .items_center()
                .child(crate::ui::skeleton_line(&theme, format!("f-sk-{side}-{i}"), 180.))
                .child(div().flex_1())
                .child(crate::ui::skeleton_line(&theme, format!("f-sk2-{side}-{i}"), 60.))
                .into_any_element(),
            Line::Heading(text) => h_flex().w_full().h(px(30.)).px(px(PANE_PX)).items_end().pb(px(4.)).text_size(px(12.5)).text_color(theme.muted_foreground).child(*text).into_any_element(),
            Line::Items(range) => {
                let rows = p.shown_rows();
                let items: Vec<AnyElement> = range.clone().filter_map(|i| rows.rows.get(i).map(|r| self.item(side, i, r, cx))).collect();
                self.across_line(p, items)
            }
            Line::Arriving(range) => {
                let muted = theme.muted_foreground;
                let items: Vec<AnyElement> = arriving[range.clone()]
                    .iter()
                    .enumerate()
                    .map(|(k, (name, done))| match p.view {
                        View::Details => h_flex()
                            .id(SharedString::from(format!("f-incoming-{side}-{}", range.start + k)))
                            .w_full()
                            .h(px(ROW_H))
                            .px(px(PANE_PX))
                            .text_sm()
                            .child(row_cols(
                                shown,
                                w,
                                h_flex().gap(px(10.)).items_center().min_w_0().child(type_icon(name, false).size_4().text_color(muted)).child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(name.clone())).into_any_element(),
                                div().text_color(muted).child(bytes_label(*done)).into_any_element(),
                                div().text_color(muted).child(t!("copying…")).into_any_element(),
                                None,
                            ))
                            .into_any_element(),
                        v => self.cell(&theme, v, name, None, Some(t!("copying…")), type_icon(name, false).text_color(muted), None).opacity(0.7).into_any_element(),
                    })
                    .collect();
                self.across_line(p, items)
            }
        }
    }

    /// The items of one line: a row in Details, side by side else.
    fn across_line(&self, p: &Pane, items: Vec<AnyElement>) -> AnyElement {
        if p.view == View::Details {
            return v_flex().w_full().children(items).into_any_element();
        }
        let across = p.across.get().max(1);
        let w = (p.width.get() - 2. * (PANE_PX - CELL_PX)) / across as f32;
        h_flex().w_full().items_start().px(px(PANE_PX - CELL_PX)).children(items.into_iter().map(|i| div().w(px(w)).flex_shrink_0().px(px(1.)).child(i))).into_any_element()
    }

    /// An item in List or Grid: its icon, its name (two lines in Grid) or
    /// the field that renames it, and a quiet line (the folder it was found
    /// in).
    #[allow(clippy::too_many_arguments)]
    fn cell(&self, theme: &gpui_kit::component::Theme, view: View, name: &str, rename: Option<Entity<InputState>>, note: Option<&str>, icon: Icon, found: Option<&str>) -> Div {
        let note = note.or(found).map(|n| div().w_full().overflow_hidden().whitespace_nowrap().text_ellipsis().text_size(px(12.)).text_color(theme.muted_foreground).when(view == View::Grid, |d| d.text_center()).child(n.to_string()));
        let h = view.item_h(found.is_some());
        if view == View::Grid {
            let text = match rename {
                Some(i) => div().w_full().child(Input::new(&i)).into_any_element(),
                None => div().w_full().text_center().text_size(px(13.)).line_height(px(17.)).line_clamp(2).text_ellipsis().child(name.to_string()).into_any_element(),
            };
            v_flex().w_full().h(px(h - 2.)).p(px(8.)).gap(px(4.)).items_center().rounded(px(8.)).overflow_hidden().child(icon.size(px(40.)).flex_shrink_0()).child(text).children(note)
        } else {
            let text = match rename {
                Some(i) => div().child(Input::new(&i)).into_any_element(),
                None => div().overflow_hidden().whitespace_nowrap().text_ellipsis().child(name.to_string()).into_any_element(),
            };
            h_flex().w_full().h(px(h - 2.)).px(px(CELL_PX)).gap(px(8.)).items_center().rounded(px(6.)).text_sm().child(icon.size_4().flex_shrink_0()).child(v_flex().flex_1().min_w_0().child(text).children(note))
        }
    }

    /// One item, in the pane's view, with everything it answers to.
    fn item(&self, side: usize, i: usize, r: &Entry, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let p = &self.panes[side];
        let other = 1 - side;
        let (single, writable) = (self.single, p.writable());
        let on = p.selected.contains(&r.name);
        let (folder, short) = p.split(&r.name);
        let renaming = p.rename.as_ref().filter(|(n, _)| *n == r.name).map(|(_, i)| i.clone());
        let colour = if r.dir { folder_color() } else { theme.muted_foreground };
        let icon = type_icon(short, r.dir).text_color(colour);
        let found = (!folder.is_empty()).then_some(folder);
        let id = SharedString::from(format!("f-row-{side}-{i}"));
        let el: Stateful<Div> = if p.view == View::Details {
            let name_el = h_flex()
                .gap(px(10.))
                .items_center()
                .min_w_0()
                .child(icon.size_4().flex_shrink_0())
                .child(match renaming {
                    Some(input) => div().flex_1().child(Input::new(&input)).into_any_element(),
                    None => v_flex()
                        .min_w_0()
                        .child(div().overflow_hidden().whitespace_nowrap().text_ellipsis().child(short.to_string()))
                        .children(found.map(|f| div().overflow_hidden().whitespace_nowrap().text_ellipsis().text_size(px(12.)).text_color(theme.muted_foreground).child(f.to_string())))
                        .into_any_element(),
                })
                .into_any_element();
            let size = div().text_color(theme.muted_foreground).font_features(ui::tabular()).child(if r.dir { "—".to_string() } else { bytes_label(r.size) }).into_any_element();
            let time = div().text_color(theme.muted_foreground).font_features(ui::tabular()).child(when(r.mtime)).into_any_element();
            let owner = div().text_color(theme.muted_foreground).overflow_hidden().whitespace_nowrap().child(r.owner.clone()).into_any_element();
            h_flex().id(id).w_full().h(px(p.view.item_h(found.is_some()))).px(px(PANE_PX)).text_sm().child(row_cols(p.shown(), p.cols, name_el, size, time, Some(owner)))
        } else {
            let tip = found.map(|f| format!("{short}\n{f}")).unwrap_or_else(|| short.to_string());
            self.cell(&theme, p.view, short, renaming, None, icon, found).id(id).tooltip(ui::tooltip(tip))
        };
        let drag = Drag { side, names: if on { p.picked() } else { vec![r.name.clone()] }, dir: r.dir };
        let me = cx.entity().downgrade();
        let other_label = if self.panes[other].place.is_remote() { t!("Copy to {server}", server = self.panes[other].label()) } else { t!("Copy to this computer").to_string() };
        let name = r.name.clone();
        el.when(on, |r| r.bg(theme.sidebar_accent))
            .when(!on, |r| r.hover(|r| r.bg(theme.list_hover)))
            .relative()
            .child(probe(format!("files-row {side} {}", r.name.replace(' ', "_"))))
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, e: &MouseDownEvent, window, cx| this.press_row(side, i, e, window, cx)))
            .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| this.click_row(side, i, e, window, cx)))
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, _, window, cx| {
                let p = &mut this.panes[side];
                window.focus(&p.focus, cx);
                if !p.selected.contains(&name) {
                    p.selected = [name.clone()].into();
                    (p.anchor, p.lead) = (Some(i), Some(i));
                }
                cx.notify();
            }))
            .on_drag(drag, |d, _, _, cx| cx.new(|_| d.clone()))
            .context_menu(move |menu, _, _| {
                let act = |f: fn(&mut FilesPage, usize, &mut Window, &mut Context<FilesPage>)| {
                    let m = me.clone();
                    move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                        m.update(cx, |p, cx| f(p, side, window, cx)).ok();
                    }
                };
                menu.when(!single, |m| {
                    m.item(PopupMenuItem::new(other_label.clone()).icon(Icon::empty().path("icons/download.svg")).on_click(act(|p, side, _, cx| {
                        let names = p.panes[side].picked();
                        p.copy(side, names, 1 - side, cx);
                    })))
                    .separator()
                })
                .item(PopupMenuItem::new(t!("Copy")).icon(IconName::Copy).on_click(act(|p, side, _, cx| p.clip_copy(side, cx))))
                .item(PopupMenuItem::new(t!("Cut")).icon(Icon::empty().path("icons/scissors.svg")).disabled(!writable).on_click(act(|p, side, _, cx| p.clip_cut(side, cx))))
                .item(PopupMenuItem::new(t!("Copy location")).icon(Icon::empty().path("icons/link.svg")).on_click(act(|p, side, _, cx| p.copy_location(side, cx))))
                .item(PopupMenuItem::new(t!("Paste")).icon(Icon::empty().path("icons/clipboard.svg")).disabled(!writable).on_click(act(|p, side, _, cx| p.clip_paste(side, cx))))
                .item(PopupMenuItem::new(t!("Rename")).icon(Icon::empty().path("icons/pencil.svg")).disabled(!writable).on_click(act(|p, side, w, cx| p.start_rename(side, w, cx))))
                .item(PopupMenuItem::new(t!("New folder")).icon(Icon::empty().path("icons/folder-plus.svg")).disabled(!writable).on_click(act(|p, side, w, cx| p.start_new_folder(side, w, cx))))
                .separator()
                .item(PopupMenuItem::new(t!("Delete")).icon(Icon::empty().path("icons/trash.svg")).disabled(!writable).on_click(act(|p, side, _, cx| p.confirm_delete(side, cx))))
                })
            .into_any_element()
    }

    fn pane(&self, side: usize, narrow: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let p = &self.panes[side];
        let other = 1 - side;
        let single = self.single;
        let writable = p.writable();
        let read_only = p.listing.is_some() && !writable;
        let drop_here = self.drag_over == Some(side) && writable;
        let shown_now = p.shown_rows();
        let rows = &shown_now.rows;

        // The title: where, and New folder and Read again.
        let title = h_flex()
            .h(px(52.))
            .px(px(PANE_PX))
            .gap(crate::ui::button_gap())
            .items_center()
            .child(match &p.place {
                Place::Local => Icon::empty().path("icons/monitor.svg").size_4().text_color(theme.muted_foreground).into_any_element(),
                Place::Remote(i) => div().size(px(10.)).rounded_full().bg(rgb(u32::from_str_radix(i.color.trim_start_matches('#'), 16).unwrap_or(0x1f9d55))).into_any_element(),
            })
            .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().font_weight(FontWeight::MEDIUM).child(p.label()))
            .when(p.admin, |r| r.child(ui::pill(&theme, Tone::Warn, t!("Administrator")).text_size(px(12.))))
            // The views, close together: the name needs the room.
            .child(ui::seg_track(&theme).flex_shrink_0().children(View::ALL.map(|v| {
                let on = v == p.view;
                div()
                    .id(SharedString::from(format!("f-view-{side}-{v:?}")))
                    .relative()
                    .h_full()
                    .px(px(6.))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .when(on, |d| d.bg(theme.sidebar_accent))
                    .when(!on, |d| d.hover(|d| d.bg(theme.list_hover)))
                    .child(Icon::empty().path(v.icon()).size_4().text_color(if on { theme.sidebar_accent_foreground } else { theme.muted_foreground }))
                    .child(probe(format!("files-view {side} {v:?}")))
                    .tooltip(ui::tooltip(v.label()))
                    .on_click(cx.listener(move |this, _, _, cx| this.set_view(side, v, cx)))
            })))
            .child(crate::ui::probed(
                crate::ui::button(SharedString::from(format!("f-new-{side}")))
                    .ghost()
                    
                    .icon(Icon::empty().path("icons/folder-plus.svg"))
                    .tooltip(t!("New folder"))
                    .disabled(!writable)
                    .on_click(cx.listener(move |this, _, window, cx| this.start_new_folder(side, window, cx))),
            ))
            .child(crate::ui::probed(crate::ui::button(SharedString::from(format!("f-reload-{side}"))).ghost().icon(IconName::RefreshCw).tooltip(t!("Read again")).on_click(cx.listener(move |this, _, _, cx| this.reload(side, cx)))));

        // Where: the path's parts, each a way back.
        let crumbs = p.place.crumbs(&p.path);
        let skeleton = p.loading && p.listing.is_none();
        trace_change(side, "bar", &format!("path={} skeleton={skeleton} rows={} error={}", p.path, rows.len(), p.error.is_some()));
        // The folder itself is always in view: in a narrow bar the first
        // parts give way to "…" (about 7 px a letter, its padding and ›).
        let room = (p.width.get() - 190.).max(120.);
        let need = |c: &[(String, String)]| c.iter().map(|(n, _)| n.chars().count() as f32 * 7.2 + 24.).sum::<f32>();
        let hidden = (0..crumbs.len().saturating_sub(1)).find(|i| need(&crumbs[*i..]) + if *i > 0 { 24. } else { 0. } <= room).unwrap_or(crumbs.len().saturating_sub(1));
        if crate::timing::on() {
            let one = |t: &str| t.replace(' ', "_");
            let picked: Vec<String> = p.selected.iter().map(|n| one(n)).collect();
            trace_change(side, "state", &format!(
                "view={:?} search={} found={} running={} jump={} selected={}",
                p.view,
                p.search.as_ref().map(|s| format!("[{}]", one(&s.text))).unwrap_or_default(),
                rows.len(),
                p.search.as_ref().is_some_and(|s| s.running),
                p.jump.as_ref().map(|j| format!("[{}]{}", one(&j.text), if j.none { "none" } else { "" })).unwrap_or_default(),
                picked.join("|"),
            ));
        }
        let last = crumbs.len().saturating_sub(1);
        // The bar and its text field are one box: the standard control
        // height, 8 px corners, the thin border (the focus colour while
        // typing), so switching between them moves nothing.
        let bar_box = |id: String| {
            ui::input_box()
                .id(SharedString::from(id))
                .flex_1()
                .min_w_0()
                .relative()
                .rounded(px(8.))
                .border_1()
                .overflow_hidden()
                .text_sm()
        };
        let bar = match p.edit.clone() {
            Some(input) => {
                let focus = p.focus.clone();
                bar_box(format!("f-path-edit-{side}"))
                    .border_color(if p.edit_error.is_some() { theme.danger } else { theme.ring })
                    .px(px(2.))
                    // Escape: the bar again, the folder as it was; before the
                    // window's Escape (which closes a dialog).
                    .capture_key_down(cx.listener(move |this, e: &KeyDownEvent, window, cx| {
                        if e.keystroke.key == "escape" {
                            this.cancel_edit(side, cx);
                            window.focus(&focus, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .child(div().flex_1().min_w_0().child(Input::new(&input).appearance(false).disabled(p.checking)))
                    .when(p.checking, |b| b.child(div().pr(px(8.)).text_color(theme.muted_foreground).child(t!("Checking…"))))
                    .child(probe(format!("files-path-edit {side}")))
                    .into_any_element()
            }
            None => bar_box(format!("f-path-{side}"))
                .px(px(10.))
                .gap_1()
                .items_center()
                .border_color(theme.border)
                .cursor_text()
                // Its empty part: the path as text, to type another.
                .on_click(cx.listener(move |this, _, window, cx| this.start_edit(side, window, cx)))
                .child(probe(format!("files-path {side}")))
                .when(hidden > 0, |b| b.child(div().flex_shrink_0().text_color(theme.muted_foreground).child("…")))
                .children(crumbs.into_iter().enumerate().skip(hidden).flat_map(|(i, (name, path))| {
                    let sep = (i > 0).then(|| div().text_color(theme.muted_foreground).child("›").into_any_element());
                    let part = div()
                        .id(SharedString::from(format!("f-crumb-{side}-{i}")))
                        .relative()
                        .flex_shrink_0()
                        .px_1()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .hover(|d| d.bg(theme.list_hover))
                        .when(i == last, |d| d.text_color(theme.foreground).font_weight(FontWeight::MEDIUM))
                        .when(i != last, |d| d.text_color(theme.muted_foreground))
                        .child(name)
                        .child(probe(format!("files-crumb {side} {i}")))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            // A crumb jumps there; not the bar's own click.
                            cx.stop_propagation();
                            this.go(side, path.clone(), None, cx);
                        }))
                        .into_any_element();
                    sep.into_iter().chain([part])
                }))
                .into_any_element(),
        };
        // Searching: the field in the bar's place, the same box.
        let searching_bar = p.search.as_ref().map(|s| {
            let input = s.input.clone();
            bar_box(format!("f-search-{side}"))
                .border_color(theme.ring)
                .pl(px(10.))
                .pr(px(4.))
                .gap(px(2.))
                .items_center()
                .capture_key_down(cx.listener(move |this, e: &KeyDownEvent, window, cx| match e.keystroke.key.as_str() {
                    "escape" => {
                        this.end_search(side, window, cx);
                        cx.stop_propagation();
                    }
                    "down" => {
                        this.search_to_list(side, window, cx);
                        cx.stop_propagation();
                    }
                    _ => {}
                }))
                .child(Icon::new(IconName::Search).size_4().flex_shrink_0().text_color(theme.muted_foreground))
                .child(div().flex_1().min_w_0().child(Input::new(&input).appearance(false)))
                .child(
                    div()
                        .id(SharedString::from(format!("f-search-end-{side}")))
                        .relative()
                        .flex_shrink_0()
                        .p(px(3.))
                        .rounded(px(4.))
                        .cursor_pointer()
                        .hover(|d| d.bg(theme.list_hover))
                        .child(Icon::new(IconName::Close).size_4().text_color(theme.muted_foreground))
                        .child(probe(format!("files-search-end {side}")))
                        .tooltip(ui::tooltip(t!("Close search")))
                        .on_click(cx.listener(move |this, _, window, cx| this.end_search(side, window, cx))),
                )
                .child(probe(format!("files-search {side}")))
                .with_animation(SharedString::from(format!("f-search-in-{side}")), Animation::new(std::time::Duration::from_millis(150)), |el, t| el.opacity(0.3 + 0.7 * t))
                .into_any_element()
        });
        let search_open = searching_bar.is_some();
        let bar = searching_bar.unwrap_or(bar);
        // Back, Forward and Up, at the bar's left: each off where it can't go.
        let nav = |id: &str, icon: IconName, tip: &'static str, on: bool, go: fn(&mut Self, usize, &mut Context<Self>)| {
            crate::ui::probed(
                crate::ui::button(SharedString::from(format!("f-{id}-{side}")))
                    .ghost()
                    .icon(icon)
                    .tooltip(tip)
                    .disabled(!on)
                    .on_click(cx.listener(move |this, _, _, cx| go(this, side, cx))),
            )
        };
        let can_up = !p.path.is_empty() && p.place.parent(&p.path).is_some();
        let bar = h_flex()
            .gap(crate::ui::button_gap())
            .items_center()
            .child(nav("back", IconName::ArrowLeft, t!("Back (Alt+Left)"), !p.hist.is_empty(), Self::go_back))
            .child(nav("forward", IconName::ArrowRight, t!("Forward (Alt+Right)"), !p.fwd.is_empty(), Self::go_forward))
            .child(nav("up", IconName::ArrowUp, t!("Up (Alt+Up)"), can_up, Self::up))
            .child(bar)
            .when(!search_open, |r| {
                r.child(crate::ui::probed(
                    crate::ui::button(SharedString::from(format!("f-search-open-{side}")))
                        .ghost()
                        .icon(IconName::Search)
                        .tooltip(t!("Search (Ctrl+F)"))
                        .disabled(p.path.is_empty())
                        .on_click(cx.listener(move |this, _, window, cx| this.start_search(side, window, cx))),
                ))
            });

        // Shortcuts; the one the folder is in is marked.
        let marked = p.shortcuts.iter().find(|(_, _, s)| s.trim_end_matches(['/', '\\']) == p.path.trim_end_matches(['/', '\\'])).map(|(_, _, s)| s.clone());
        let chips = h_flex().flex_wrap().gap_2().children(p.shortcuts.iter().enumerate().map(|(i, (label, icon, path))| {
            let on = marked.as_deref() == Some(path.as_str());
            let path = path.clone();
            h_flex()
                .id(SharedString::from(format!("f-chip-{side}-{i}")))
                .h(px(28.))
                .px(px(10.))
                .gap(px(6.))
                .items_center()
                .rounded_full()
                .border_1()
                .text_size(px(13.))
                .cursor_pointer()
                .when(on, |c| c.border_color(theme.primary).bg(theme.primary.opacity(0.08)).text_color(theme.primary))
                .when(!on, |c| c.border_color(theme.border).hover(|c| c.bg(theme.list_hover)))
                .relative()
                .child(shortcut_icon(icon).size_3p5())
                .child(label.clone())
                .child(probe(format!("files-chip {side} {}", label.replace(' ', "_"))))
                .on_click(cx.listener(move |this, _, _, cx| this.go(side, path.clone(), None, cx)))
        }));

        // C6: read only, and the way out on a server.
        let amber = crate::ui::warn_text(theme.background.l >= 0.5);
        let banner = read_only.then(|| {
            h_flex()
                .gap_3()
                .px(px(14.))
                .py(px(10.))
                .items_center()
                .rounded(px(8.))
                .bg(rgb(0xfdf3c7))
                .when(theme.background.l < 0.5, |b| b.bg(rgb(0x3d3413)))
                .child(Icon::empty().path("icons/lock.svg").size_4().flex_shrink_0().text_color(amber))
                .child(div().flex_1().min_w_0().text_sm().text_color(amber).child(read_only_text(p)))
                .when(matches!(&p.place, Place::Remote(i) if !crate::remote::is_windows(i)), |b| {
                    b.child(crate::ui::button(SharedString::from(format!("f-admin-{side}"))).outline().label(t!("Open as administrator")).on_click(cx.listener(move |this, _, _, cx| this.open_as_admin(side, cx))))
                })
        });

        let head = v_flex()
            .relative()
            .px(px(PANE_PX))
            .pb(px(10.))
            .gap(px(10.))
            // The layout test checks this part's right padding.
            .child(crate::ui::layout_probe("panel"))
            .child(bar)
            // A folder that did not open: why, under the bar (the bar is
            // back on the folder before).
            .children(p.edit_error.clone().or_else(|| p.error.clone()).map(|e| div().id(SharedString::from(format!("f-error-{side}"))).text_sm().text_color(theme.danger).child(e)))
            .child(chips)
            .children(banner);

        // The table.
        let shown = p.shown();
        let w = p.cols;
        let cols = |name: AnyElement, size: AnyElement, time: AnyElement, owner: Option<AnyElement>| row_cols(shown, w, name, size, time, owner);
        // A header cell: a click sorts by it (again: backwards), the arrow
        // in a slot of its own (always there, so nothing moves); its left
        // edge a handle that widens it (Size, Modified, Owner).
        let (sort, desc) = (p.sort, p.desc);
        let sorted = !(p.searching() && p.search.as_ref().is_some_and(|s| s.by_fit));
        let sorter = |key: SortCol, label: &'static str, end: bool, cx: &mut Context<Self>| -> Stateful<Div> {
            let on = sorted && sort == key;
            let arrow = div()
                .w(px(12.))
                .flex_shrink_0()
                .flex()
                .justify_center()
                .when(on, |d| d.child(Icon::new(if desc { IconName::ChevronDown } else { IconName::ChevronUp }).size(px(12.)).text_color(theme.foreground)));
            let text = div().when(on, |d| d.text_color(theme.foreground)).child(label);
            let (first, second) = if end { (arrow.into_any_element(), text.into_any_element()) } else { (text.into_any_element(), arrow.into_any_element()) };
            h_flex()
                .id(SharedString::from(format!("f-sort-{side}-{key:?}")))
                .relative()
                .h(px(22.))
                .px(px(4.))
                .gap(px(2.))
                .items_center()
                .rounded(px(4.))
                .cursor_pointer()
                .hover(|d| d.bg(theme.list_hover).text_color(theme.foreground))
                // Right-aligned columns: the arrow before the label, which
                // stays over its values.
                .child(first)
                .child(second)
                .child(probe(format!("files-sort {side} {key:?}")))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let p = &mut this.panes[side];
                    if let Some(s) = p.search.as_mut().filter(|s| s.by_fit) {
                        // Searching: from best first to this order.
                        s.by_fit = false;
                        p.rev += 1;
                        (p.sort, p.desc) = (key, false);
                    } else if p.sort == key {
                        p.desc = !p.desc;
                    } else {
                        p.sort = key;
                        p.desc = false;
                    }
                    cx.notify();
                }))
        };
        let handle = |col: usize, key: SortCol, label: &'static str, end: bool, cx: &mut Context<Self>| -> AnyElement {
            div()
                .relative()
                .size_full()
                .flex()
                .items_center()
                .when(end, |d| d.justify_end())
                .child(sorter(key, label, end, cx))
                .child(
                    div()
                        .id(SharedString::from(format!("f-colh-{side}-{col}")))
                        .absolute()
                        .top_0()
                        .bottom_0()
                        // Inside the cell (it clips): its left edge.
                        .left_0()
                        .w(px(8.))
                        .cursor_col_resize()
                        .group(SharedString::from(format!("f-colg-{side}-{col}")))
                        .flex()
                        .items_center()
                        .child(div().w(px(2.)).h(px(14.)).rounded_full().group_hover(SharedString::from(format!("f-colg-{side}-{col}")), |d| d.bg(theme.primary)))
                        .on_drag(ColDrag { side, col }, |_, _, _, cx| cx.new(|_| NoDrag))
                        .on_click(cx.listener(move |this, e: &ClickEvent, _, cx| {
                            // Not a sort: the handle's own click.
                            cx.stop_propagation();
                            // Twice: back to its width before dragging.
                            if e.click_count() >= 2 {
                                this.panes[side].cols[col] = COLS[col];
                                this.save_layout();
                                cx.notify();
                            }
                        })),
                )
                .into_any_element()
        };
        let header = h_flex()
            .h(px(30.))
            .px(px(PANE_PX))
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .text_size(px(12.5))
            .text_color(theme.muted_foreground)
            .when(p.view != View::Details, |h| {
                h.gap(px(8.)).child(div().ml(px(-4.)).child(sorter(SortCol::Name, t!("Name"), false, cx))).child(sorter(SortCol::Size, t!("Size"), false, cx)).child(sorter(SortCol::Modified, t!("Modified"), false, cx)).when(shown[2], |h| h.child(sorter(SortCol::Owner, t!("Owner"), false, cx)))
            })
            .when(p.view == View::Details, |h| h.child({
                let name = div().ml(px(-4.)).flex().child(sorter(SortCol::Name, t!("Name"), false, cx)).into_any_element();
                let (size, time, owner) = (handle(0, SortCol::Size, t!("Size"), true, cx), handle(1, SortCol::Modified, t!("Modified"), true, cx), handle(2, SortCol::Owner, t!("Owner"), false, cx));
                cols(name, size, time, Some(owner))
            }))
            .on_drag_move::<ColDrag>(cx.listener(move |this, e: &DragMoveEvent<ColDrag>, _, cx| {
                let d = e.drag(cx).clone();
                if d.side != side {
                    return;
                }
                let p = &mut this.panes[side];
                let shown = p.shown();
                // The column's right edge: the header's, less padding and
                // the columns right of it.
                let right = f32::from(e.bounds.right()) - PANE_PX - ((d.col + 1)..3).filter(|&i| shown[i]).map(|i| p.cols[i] + COL_GAP).sum::<f32>();
                let inner = f32::from(e.bounds.size.width) - 2. * PANE_PX;
                let others: f32 = (0..3).filter(|&i| shown[i] && i != d.col).map(|i| p.cols[i] + COL_GAP).sum();
                let max = (inner - NAME_MIN - others - COL_GAP).clamp(48., 320.);
                let want = (right - f32::from(e.event.position.x)).clamp(48., max);
                if (want - p.cols[d.col]).abs() >= 1. {
                    p.cols[d.col] = want.round();
                    cx.notify();
                }
            }))
            .on_drop(cx.listener(|this, _: &ColDrag, _, _| this.save_layout()));
        // The list: only the lines in view are drawn.
        let arriving: Rc<Vec<(String, u64)>> = Rc::new(self.transfers.read(cx).copying_into(&p.place.key(), &p.path).into_iter().filter(|(n, _)| !rows.iter().any(|r| r.name == *n)).collect());
        let inner = p.width.get() - 2. * (PANE_PX - CELL_PX);
        p.across.set(if p.view == View::Details { 1 } else { ((inner / p.view.item_w()).floor() as usize).max(1) });
        let (lines, heights) = p.lines(arriving.len());
        // An item to bring into view (selected by a key, or coming back to
        // a folder).
        if let Some(line) = p.reveal.as_ref().and_then(|n| rows.iter().position(|r| r.name == *n)).and_then(|i| lines.iter().position(|l| matches!(l, Line::Items(r) if r.contains(&i)))) {
            p.scroll.scroll_to_item(line, ScrollStrategy::Nearest);
        }
        let empty = (!skeleton && p.listing.is_some() && lines.is_empty()).then(|| {
            div().px(px(PANE_PX)).py_3().text_sm().text_color(theme.muted_foreground).child(match p.search.as_ref().filter(|_| p.searching()) {
                Some(s) if s.running => t!("Searching subfolders…").to_string(),
                Some(s) => t!("Nothing matches {text}.", text = s.text.trim()),
                None => t!("Nothing here.").to_string(),
            })
        });
        let sizes = Rc::new(heights.iter().map(|h| size(px(100.), px(*h))).collect::<Vec<_>>());
        let list = div()
            .relative()
            .flex_1()
            .min_h_0()
            .children(empty)
            .when(!lines.is_empty(), |d| {
                d.child(
                    gpui_kit::component::v_virtual_list(cx.entity(), SharedString::from(format!("f-rows-{side}")), sizes, move |this, range, _, cx| {
                        range.filter_map(|i| lines.get(i).map(|l| this.line(side, l, &arriving, cx))).collect::<Vec<_>>()
                    })
                    .track_scroll(&p.scroll),
                )
                .vertical_scrollbar(&p.scroll)
            });

        // The foot: what is selected and the copy across, or what is here;
        // while a drag hovers, where it goes (C2).
        let selected_bytes: u64 = rows.iter().filter(|r| p.selected.contains(&r.name)).map(|r| r.size).sum();
        let n = rows.len();
        let jump = p.jump.as_ref().map(|j| {
            let colour = if j.none { theme.danger } else { theme.foreground };
            h_flex()
                .flex_1()
                .min_w_0()
                .gap(px(6.))
                .items_center()
                .text_sm()
                .text_color(colour)
                .child(Icon::new(IconName::Search).size(px(14.)).flex_shrink_0().text_color(colour))
                .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(j.text.clone()))
                .child(probe(format!("files-jump {side}")))
        });
        let foot_text = if drop_here {
            let k = if self.drag_count > 0 { self.drag_count } else { self.panes[other].selected.len().max(1) };
            if k == 1 { t!("Drop to copy 1 item into {folder}", folder = p.path) } else { t!("Drop to copy {count} items into {folder}", count = k, folder = p.path) }
        } else if !p.selected.is_empty() {
            if selected_bytes > 0 { t!("{count} selected · {size}", count = p.selected.len(), size = bytes_label(selected_bytes)) } else { t!("{count} selected", count = p.selected.len()) }
        } else if let Some(s) = p.search.as_ref().filter(|_| p.searching()) {
            match (&s.error, s.running, s.more) {
                (Some(e), _, _) => t!("{count} found. Subfolders could not be searched: {error}", count = n, error = e),
                (_, true, _) => t!("{count} found, searching subfolders…", count = n),
                (_, _, true) => t!("{count} found, only the first {max} from subfolders", count = n, max = find::MAX),
                _ => t!("{count} found", count = n),
            }
        } else {
            let free = p.listing.as_ref().and_then(|l| l.free).filter(|_| p.place.is_remote()).map(crate::manager::backup::free_label);
            let items = if n == 1 { t!("1 item").to_string() } else { t!("{count} items", count = n) };
            match free {
                _ if read_only => t!("{items} · read only", items = items),
                Some(free) => t!("{items} · {size} free", items = items, size = free),
                None => items,
            }
        };
        let foot = h_flex()
            .min_h(px(56.))
            .px(px(PANE_PX))
            .gap(crate::ui::button_gap())
            .items_center()
            .border_t_1()
            .border_color(theme.border)
            .child(jump.filter(|_| !drop_here).unwrap_or_else(|| div().flex_1().min_w_0().text_sm().text_color(if drop_here { theme.primary } else { theme.muted_foreground }).overflow_hidden().whitespace_nowrap().text_ellipsis().child(foot_text)))
            .when(!self.single && !p.selected.is_empty() && !drop_here, |r| {
                let label = if self.panes[other].place.is_remote() { t!("Copy to server") } else if p.place.is_remote() { t!("Copy to this computer") } else { t!("Copy to the other side") };
                r.child(crate::ui::button(SharedString::from(format!("f-copy-{side}"))).primary().icon(IconName::ArrowRight).label(label).disabled(!self.panes[other].writable()).on_click(cx.listener(move |this, _, _, cx| {
                    let names = this.panes[side].picked();
                    this.copy(side, names, 1 - side, cx);
                })))
            });

        let focus = p.focus.clone();
        let measured = p.width.clone();
        v_flex()
            .id(SharedString::from(format!("f-pane-{side}")))
            .relative()
            // Its width as drawn: the columns that fit follow it.
            .child(
                canvas(
                    move |b, window, _| {
                        let w = f32::from(b.size.width);
                        if (measured.get() - w).abs() > 0.5 {
                            measured.set(w);
                            window.refresh();
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .track_focus(&focus)
            .on_key_down(cx.listener(move |this, e: &KeyDownEvent, window, cx| this.key(side, e, window, cx)))
            .flex_1()
            .min_w_0()
            .when(narrow, |c| c.h(px(460.)).flex_none())
            .when(!narrow, |c| c.h_full())
            .overflow_hidden()
            .rounded(px(ui::PANEL_RADIUS))
            .bg(theme.background)
            .border_1()
            .border_color(if drop_here { theme.primary } else { theme.border })
            .when(drop_here, |c| c.border_2())
            .child(title)
            .child(head)
            .child(header)
            .child(list)
            .child(foot)
            .on_drag_move::<Drag>(cx.listener(move |this, e: &DragMoveEvent<Drag>, _, cx| {
                let inside = e.bounds.contains(&e.event.position);
                let (src, count) = { let d = e.drag(cx); (d.side, d.names.len()) };
                this.drag_count = count;
                let want = if inside && src != side { Some(side) } else if this.drag_over == Some(side) { None } else { this.drag_over };
                if this.drag_over != want {
                    this.drag_over = want;
                    cx.notify();
                }
            }))
            .on_drop(cx.listener(move |this, d: &Drag, _, cx| {
                this.drag_over = None;
                if d.side != side {
                    this.copy(d.side, d.names.clone(), side, cx);
                }
                cx.notify();
            }))
            .into_any_element()
    }
}

impl Render for FilesPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some((_, f)) = self.refocus.take() {
            window.focus(&f, cx);
        }
        // Screens: the path field once its side has a folder.
        if let Some((side, typed)) = self.debug_edit.take() {
            if self.panes[side].listing.is_some() {
                self.start_edit(side, window, cx);
                if let (false, Some(input)) = (typed.is_empty(), self.panes[side].edit.clone()) {
                    input.update(cx, |i, cx| i.set_value(typed.clone(), window, cx));
                    self.submit_edit(side, typed, window, cx);
                }
            } else {
                self.debug_edit = Some((side, typed));
            }
        }
        let theme = cx.theme().clone();
        if !cx.has_active_drag() && self.drag_over.is_some() && std::env::var_os("SPM_DEBUG_FILES_STATE").is_none() {
            self.drag_over = None;
        }
        let narrow = narrow(window);
        // Screens: a search or typed letters (SPM_DEBUG_FILES_SEARCH=<left>|<right>, SPM_DEBUG_FILES_TYPE=<text>).
        #[cfg(debug_assertions)]
        if let Some(v) = self.debug_search.take() {
            if (0..if self.single { 1 } else { 2 }).all(|s| self.panes[s].listing.is_some()) {
                for (side, text) in v.split('|').enumerate().take(2).filter(|(_, t)| !t.is_empty()) {
                    self.start_search(side, window, cx);
                    if let Some(i) = self.panes[side].search.as_ref().map(|s| s.input.clone()) {
                        i.update(cx, |i, cx| i.set_value(text.to_string(), window, cx));
                    }
                    if let Some(s) = self.panes[side].search.as_mut() {
                        s.text = text.to_string();
                    }
                    self.panes[side].rev += 1;
                    self.search_below(side, cx);
                }
                if let Ok(t) = std::env::var("SPM_DEBUG_FILES_TYPE") {
                    self.jump(0, t, cx);
                }
            } else {
                self.debug_search = Some(v);
            }
        }
        let left = self.pane(0, narrow, cx);
        let single = self.single;
        let right = if single { div().into_any_element() } else { self.pane(1, narrow, cx) };
        for p in &mut self.panes {
            if p.reveal.as_ref().is_some_and(|n| p.shown_rows().rows.iter().any(|r| r.name == *n)) {
                p.reveal = None;
            }
        }
        // Screens: the drag's card over the right pane (C2).
        let fake_drag = (self.drag_over == Some(1) && !cx.has_active_drag()).then(|| {
            let names: Vec<String> = self.panes[0].selected.iter().cloned().collect();
            div().absolute().top(px(250.)).left(px(120.)).child(drag_card(&theme, &names, false))
        });
        let me = cx.entity().downgrade();
        let shown = if single { 1 } else { 2 };
        let busy = self.panes[..shown].iter().any(|p| p.loading);
        let refresh = crate::ui::refresh_button("f-reload", busy, window, move |_, cx| {
            me.update(cx, |this, cx| {
                this.reload(0, cx);
                if !this.single {
                    this.reload(1, cx);
                }
            })
            .ok();
        });
        let dbg = ui::debug_stale();
        let stale = self.panes[..shown].iter().find_map(|p| p.stale.as_deref().map(|e| (e, p.updated_at.as_deref()))).or(dbg.as_deref().map(|e| (e, Some("21:05")))).filter(|_| !busy).map(|(e, at)| ui::stale_note(&theme, "files-stale", e, at));
        let panes = if single {
            v_flex().flex_1().min_h_0().child(left).into_any_element()
        } else if narrow {
            v_flex().gap(px(crate::ui::GAP)).child(left).child(div().relative().child(right).children(fake_drag)).into_any_element()
        } else {
            let r = self.split;
            let grow = |d: Div, g: f32| {
                let mut d = d.flex_basis(px(0.)).min_w(px(PANE_MIN)).h_full().flex();
                d.style().flex_grow = Some(g);
                d.style().flex_shrink = Some(1.);
                d
            };
            let active = self.splitting && cx.has_active_drag();
            let splitter = div()
                .id("f-split")
                .w(px(GUTTER))
                .h_full()
                .flex_shrink_0()
                .flex()
                .justify_center()
                .cursor_col_resize()
                .group("f-split")
                .child(div().w(px(2.)).h_full().rounded_full().when(active, |d| d.bg(theme.primary)).group_hover("f-split", |d| d.bg(theme.primary)))
                .on_drag(SplitDrag, |_, _, _, cx| cx.new(|_| NoDrag))
                .on_click(cx.listener(|this, e: &ClickEvent, _, cx| {
                    // Twice: half and half again.
                    if e.click_count() >= 2 {
                        this.split = 0.5;
                        this.save_layout();
                        cx.notify();
                    }
                }));
            h_flex()
                .id("f-panes")
                .flex_1()
                .min_h_0()
                .items_stretch()
                .child(grow(div(), r).child(left))
                .child(splitter)
                .child(grow(div().relative(), 1. - r).child(right).children(fake_drag))
                .on_drag_move::<SplitDrag>(cx.listener(|this, e: &DragMoveEvent<SplitDrag>, _, cx| {
                    let avail = f32::from(e.bounds.size.width) - GUTTER;
                    if avail <= 2. * PANE_MIN {
                        return;
                    }
                    let x = f32::from(e.event.position.x - e.bounds.left()) - GUTTER / 2.;
                    let r = (x / avail).clamp(PANE_MIN / avail, 1. - PANE_MIN / avail);
                    this.splitting = true;
                    if (r - this.split).abs() > 0.001 {
                        this.split = r;
                        cx.notify();
                    }
                }))
                .on_drop(cx.listener(|this, _: &SplitDrag, _, cx| {
                    this.splitting = false;
                    this.save_layout();
                    cx.notify();
                }))
                .into_any_element()
        };
        let page = v_flex()
            .id("page")
            .flex_1()
            .min_w_0()
            .h_full()
            .p(px(ui::PAGE_PAD))
            .gap(px(ui::GAP))
            .bg(theme.muted)
            .child(h_flex().min_h(px(32.)).items_center().child(div().flex_1().text_size(px(22.)).font_weight(FontWeight::MEDIUM).child(t!("Files"))).child(h_flex().gap_3().items_center().children(stale).child(crate::ui::probed(refresh))))
            .child(panes);
        // The short note, bottom centre over the page (fades in).
        let toast = self.toast.as_ref().map(|(text, _)| {
            div().absolute().bottom(px(24.)).left_0().right_0().flex().justify_center().child(
                div()
                    .px(px(14.))
                    .py(px(8.))
                    .rounded(px(8.))
                    .bg(theme.foreground)
                    .text_color(theme.background)
                    .text_sm()
                    .shadow_md()
                    .child(text.clone())
                    .with_animation(SharedString::from(format!("toast-{text}")), Animation::new(std::time::Duration::from_millis(150)), |el, t| el.opacity(t)),
            )
        });
        // Narrow: the whole page scrolls (the panes stack), with the shared bar.
        let page = if narrow { page.overflow_y_scrollbar().into_any_element() } else { page.into_any_element() };
        div().relative().flex().flex_1().min_w_0().h_full().child(page).children(toast)
    }
}

/// What the splitter and the header's column edges drag (nothing drawn).
#[derive(Clone)]
struct SplitDrag;
#[derive(Clone)]
struct ColDrag {
    side: usize,
    col: usize,
}
struct NoDrag;
impl Render for NoDrag {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl FilesPage {
    /// Keep the split and the columns with the window's state.
    fn save_layout(&self) {
        crate::manager::session::set_files(self.split, [self.panes[0].cols, self.panes[1].cols]);
    }
}

/// Click tests: where a crumb, chip or row is (`LAYOUT files-… l r t b`
/// with SPM_DEBUG_LAYOUT; written when it moves).
fn probe(name: String) -> AnyElement {
    if !(cfg!(debug_assertions) && std::env::var_os("SPM_DEBUG_LAYOUT").is_some()) {
        return div().into_any_element();
    }
    canvas(
        move |b, _, _| {
            let v = [b.origin.x, b.origin.x + b.size.width, b.origin.y, b.origin.y + b.size.height].map(|x| f32::from(x).round() as i32);
            static LAST: Mutex<Option<std::collections::HashMap<String, [i32; 4]>>> = Mutex::new(None);
            let mut g = LAST.lock().unwrap_or_else(|e| e.into_inner());
            if g.get_or_insert_with(Default::default).insert(name.clone(), v) != Some(v) {
                eprintln!("LAYOUT {name} {} {} {} {}", v[0], v[1], v[2], v[3]);
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
    .into_any_element()
}

/// Click tests: what a pane shows, as a timing mark when it changes
/// (SPM_DEBUG_TIMING): `TIMING files-bar side=1 path=… skeleton=…`.
fn trace_change(side: usize, what: &str, now: &str) {
    if !crate::timing::on() {
        return;
    }
    static LAST: Mutex<Option<std::collections::HashMap<(usize, String), String>>> = Mutex::new(None);
    let mut g = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let last = g.get_or_insert_with(Default::default).entry((side, what.to_string())).or_default();
    if *last != now {
        *last = now.to_string();
        drop(g);
        crate::timing::mark(&format!("files-{what} side={side} {now}"));
    }
}

/// How long a folder's listing is shown at once when it is opened again
/// (then listed again behind it): 45 s, long enough to go back and forth
/// and to open what was read ahead, short enough that a cached listing is
/// rarely far from the folder.
const CACHE_FOR: std::time::Duration = std::time::Duration::from_secs(45);

/// The folders in a folder read ahead after it opens.
const AHEAD_MAX: usize = 50;

/// Click tests: the next listing held back by the milliseconds written in
/// the file SPM_DEBUG_FILES_HOLD names (the file is removed).
fn debug_hold() -> Option<std::time::Duration> {
    if !cfg!(debug_assertions) {
        return None;
    }
    let f = std::env::var_os("SPM_DEBUG_FILES_HOLD")?;
    let ms: u64 = std::fs::read_to_string(&f).ok()?.trim().parse().ok()?;
    let _ = std::fs::remove_file(&f);
    Some(std::time::Duration::from_millis(ms))
}

/// How long the short note stays.
const TOAST_FOR: std::time::Duration = std::time::Duration::from_millis(1800);

/// A path as its system writes it: an SFTP path on a Windows server
/// ("/C:/Users/x") as Windows writes it ("C:\\Users\\x").
fn os_path(p: &str, windows: bool) -> String {
    if !windows {
        return p.to_string();
    }
    let t = p.strip_prefix('/').filter(|r| r.as_bytes().get(1) == Some(&b':')).unwrap_or(p);
    t.replace('/', "\\")
}

// -- C7: delete ----------------------------------------------------------------

struct DeleteBody {
    rows: Vec<Entry>,
    note: &'static str,
}

impl Render for DeleteBody {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let mut list = v_flex().id("del-list").max_h(px(240.)).rounded(px(8.)).border_1().border_color(theme.border).py_1();
        for r in &self.rows {
            list = list.child(
                h_flex()
                    .h(px(34.))
                    .px(px(14.))
                    .gap(px(10.))
                    .items_center()
                    .text_sm()
                    .child(type_icon(&r.name, r.dir).size_4().text_color(if r.dir { folder_color() } else { theme.muted_foreground }))
                    .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(r.name.clone()))
                    .child(div().text_color(theme.muted_foreground).child(if r.dir { t!("folder").to_string() } else { bytes_label(r.size) })),
            );
        }
        v_flex().gap(px(14.)).child(crate::ui::scroll_y(list)).child(div().text_sm().text_color(theme.muted_foreground).child(self.note))
    }
}

struct DeleteFooter {
    me: WeakEntity<FilesPage>,
    side: usize,
    paths: Vec<String>,
}

impl Render for DeleteFooter {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (me, side, paths) = (self.me.clone(), self.side, self.paths.clone());
        h_flex()
            .w_full()
            .gap(crate::ui::button_gap())
            .justify_end()
            .child(crate::ui::probed(crate::ui::button("del-cancel").outline().label(t!("Cancel")).on_click(|_, _, cx| crate::modal::close(cx))))
            .child(crate::ui::probed(crate::modal::danger_button(cx.theme(), "del-go", t!("Delete").into(), move |_, _, cx| {
                crate::modal::close(cx);
                me.update(cx, |p, cx| p.delete(side, paths.clone(), cx)).ok();
            })))
    }
}

#[cfg(test)]
mod location_tests {
    #[test]
    fn the_second_press_opens_a_folder_but_not_with_shift_or_ctrl() {
        use gpui_kit::Modifiers;
        let none = Modifiers::default();
        assert!(!super::opens_on_press(1, none));
        assert!(super::opens_on_press(2, none));
        assert!(!super::opens_on_press(3, none));
        assert!(!super::opens_on_press(2, Modifiers { shift: true, ..Default::default() }));
        assert!(!super::opens_on_press(2, Modifiers { control: true, ..Default::default() }));
    }

    use super::os_path;

    #[test]
    fn what_is_inside_a_selected_folder_is_not_taken_twice() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(super::outermost(v(&["a", "a/b", "a/b/c.txt", "ab", "d/e"]), '/'), v(&["a", "ab", "d/e"]));
        assert_eq!(super::outermost(v(&["x\\y", "x"]), '\\'), v(&["x"]));
    }

    #[test]
    fn sorting_keeps_folders_first_and_names_natural() {
        use super::{SortCol, sort_rows, Entry};
        let e = |n: &str, dir: bool, size: u64, t: i64, o: &str| Entry { name: n.into(), dir, size, mtime: Some(t), owner: o.into() };
        let rows = vec![e("file10.txt", false, 50, 3, "root"), e("File2.txt", false, 900, 1, "ops"), e(".env", false, 5, 9, "ops"), e("logs", true, 0, 2, "root"), e("Backups", true, 0, 5, "ops")];
        let names = |col, desc| {
            let mut r = rows.clone();
            sort_rows(&mut r, col, desc);
            r.into_iter().map(|e| e.name).collect::<Vec<_>>()
        };
        assert_eq!(names(SortCol::Name, false), ["Backups", "logs", "File2.txt", "file10.txt", ".env"]);
        assert_eq!(names(SortCol::Name, true), ["logs", "Backups", ".env", "file10.txt", "File2.txt"]);
        assert_eq!(names(SortCol::Size, false), ["Backups", "logs", ".env", "file10.txt", "File2.txt"]);
        assert_eq!(names(SortCol::Size, true), ["logs", "Backups", "File2.txt", "file10.txt", ".env"]);
        assert_eq!(names(SortCol::Modified, true), ["Backups", "logs", ".env", "file10.txt", "File2.txt"]);
        assert_eq!(names(SortCol::Owner, false), ["Backups", "logs", "File2.txt", ".env", "file10.txt"]);
        assert_eq!(super::natural_cmp("a02", "a2"), std::cmp::Ordering::Greater);
        assert_eq!(super::natural_cmp("v9", "V10"), std::cmp::Ordering::Less);
    }

    #[test]
    fn locations_as_the_system_writes_them() {
        assert_eq!(os_path("/opt/sentient/backups", false), "/opt/sentient/backups");
        assert_eq!(os_path("/C:/Users/ops/file.txt", true), "C:\\Users\\ops\\file.txt");
        assert_eq!(os_path("/home/x", true), "\\home\\x");
    }
}
