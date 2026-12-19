//! The stage page's add-element dialog asks one question — "what goes in
//! next" — over two provenances: catalog pieces and this bundle. So it takes
//! the state and not the picture.

use std::collections::HashMap;

use luma_core::{LibraryError, Luma};
use luma_lib::fixtures::library::Package;
use luma_lib::models::fixtures::FixtureEntry;
use luma_ui::node::{AgentNode as _, NodeFlags, Role};
use luma_ui::text_input::{self, TextInput};
use rune::{El, Tx, el};

/// How many definitions a page holds. Big enough that the common search lands
/// in one, small enough that the empty query does not decode the whole bundle.
pub(crate) const PAGE: usize = 60;

pub(crate) const FIELD_KEY: &str = "stage/chooser/search";

/// Fixtures that can be placed, and packages that have to be downloaded first.
pub(crate) type Found = (Vec<FixtureEntry>, Vec<Package>);

pub(crate) struct FixtureLibrary {
    pub(crate) field: TextInput,
    /// What the field says when it is empty, and the name it answers to in the
    /// automation tree. The stage page's one field also narrows catalog
    /// pieces.
    placeholder: String,
    /// The field is the editor; this is what the fetch was issued for.
    query: String,
    entries: Vec<FixtureEntry>,
    packages: Vec<Package>,
    exhausted: bool,
    loading: bool,
    generation: u64,
    /// What the chooser's footer says about the library, read when the
    /// chooser opens.
    pub(crate) shelf: Option<String>,
    pub(crate) import: Import,
    /// What the preview says of an imported fixture, by path: its definition
    /// knows, and a search result does not.
    pub(crate) imported: HashMap<String, String>,
}

/// Where the last GDTF import stands.
#[derive(Default)]
pub(crate) enum Import {
    #[default]
    Idle,
    Running,
    /// A package of this name is on its way.
    Downloading(String),
    /// It was refused, or some of its modes were.
    Refused(String),
}

impl Import {
    /// One file at a time: the dialog has one line to say how it went.
    pub(crate) fn busy(&self) -> bool {
        matches!(self, Self::Running | Self::Downloading(_))
    }
}

/// What the chooser's footer says about the library: how current it is and
/// how much it holds, or that a newer one is downloaded. One or the other:
/// the footer has room for a short line beside its key hints.
pub(crate) fn shelf_line(shelf: &luma_lib::fixtures::library::Shelf) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    if shelf.newer_waiting {
        return "Newer library at next launch".into();
    }
    let (_, month, day) = shelf.version.date();
    let date = match MONTHS.get((month as usize).wrapping_sub(1)) {
        Some(month) => format!("{day} {month}"),
        None => shelf.version.to_string(),
    };
    format!("Library updated {date} · {} fixtures", shelf.fixtures)
}

/// Reads the library's index and two directories: not for the UI thread.
pub(crate) fn read_shelf() -> Option<String> {
    let storage = luma_core::library::config_dir().ok()?;
    let resources_root = luma_lib::resources::resources_root().ok()?;
    luma_lib::fixtures::library::shelf(&resources_root, &storage)
        .as_ref()
        .map(shelf_line)
}

impl FixtureLibrary {
    pub(crate) fn new(placeholder: &str) -> Self {
        let mut field = TextInput::search(placeholder);
        field.set_text_size(14.0);
        Self {
            field,
            placeholder: placeholder.to_string(),
            query: String::new(),
            entries: Vec::new(),
            packages: Vec::new(),
            exhausted: false,
            loading: true,
            generation: 0,
            shelf: None,
            import: Import::Idle,
            imported: HashMap::new(),
        }
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) fn entries(&self) -> &[FixtureEntry] {
        &self.entries
    }

    pub(crate) fn packages(&self) -> &[Package] {
        &self.packages
    }

    pub(crate) fn query(&self) -> &str {
        &self.query
    }

    /// A list that kept the old rows while the new page flew would be answering
    /// a question nobody asked any more.
    pub(crate) fn set_query(&mut self, query: String) {
        self.query = query;
        self.entries.clear();
        self.packages.clear();
        self.exhausted = false;
        // A page still flying for the old query lands under the old
        // generation and is dropped, so nothing is in flight for this one.
        self.loading = false;
        self.generation += 1;
    }

    /// The fixtures a file just added, listed in place of the search.
    pub(crate) fn show(&mut self, added: Vec<FixtureEntry>) {
        self.set_query(String::new());
        self.field.set_text("");
        self.entries = added;
        self.exhausted = true;
    }

    /// `None` when there is nothing left to ask for or a page is already in
    /// flight — which is what makes "call this on scroll" safe to do every
    /// frame.
    pub(crate) fn next_page(&mut self) -> Option<(String, usize, usize)> {
        if self.exhausted || self.loading {
            return None;
        }
        self.loading = true;
        Some((self.query.clone(), self.entries.len(), self.packages.len()))
    }

    pub(crate) fn landed(&mut self, generation: u64, page: Result<Found, LibraryError>) {
        if generation != self.generation {
            return;
        }
        self.loading = false;
        match page {
            Ok((fixtures, packages)) => {
                self.exhausted = fixtures.len() < PAGE && packages.len() < PAGE;
                self.entries.extend(fixtures);
                self.packages.extend(packages);
            }
            // A page that did not come is a list that stops short; the
            // dialog has no line of its own for it.
            Err(error) => log::warn!("could not search the fixture library: {error}"),
        }
    }
}

/// `on_key` runs before the editor: the dialog's list keys.
pub(crate) fn search_field(
    state: &FixtureLibrary,
    on_key: impl Fn(&mut Luma, &rune::KeyEvent, &mut Tx) -> bool + 'static,
) -> El {
    let focused = state.field.is_focused();
    el().grow(1.0)
        .min_w(0.0)
        .child(
            state
                .field
                .view(|s: &mut Luma| &mut super::page_mut(s).library.field)
                .key(FIELD_KEY)
                .on_key(on_key)
                .on_event(|s: &mut Luma, event, tx| {
                    if event == text_input::Event::Edited {
                        let query = super::page_mut(s).library.field.text().to_string();
                        super::chooser::fixture_query(s, query, tx);
                    }
                })
                .build(),
        )
        .agent_node_with(
            Role::Input,
            state.placeholder.clone(),
            NodeFlags::focused(focused),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixtures(len: usize) -> Vec<FixtureEntry> {
        (0..len)
            .map(|i| FixtureEntry {
                manufacturer: "Acme".into(),
                model: format!("Model {i}"),
                path: format!("lib:{i}"),
                library: None,
            })
            .collect()
    }

    fn page(len: usize) -> Result<Found, LibraryError> {
        Ok((fixtures(len), Vec::new()))
    }

    fn packages(len: usize) -> Vec<Package> {
        let package = serde_json::from_value(serde_json::json!({
            "id": "acme/new", "manufacturer": "Acme", "model": "New", "modes": [],
            "gdtf": { "sha256": "0".repeat(64), "bytes": 1 },
        }));
        vec![package.unwrap(); len]
    }

    #[test]
    fn the_shelf_line_dates_the_library_and_says_when_a_newer_one_waits() {
        use luma_lib::fixtures::library::{Shelf, Version};
        let shelf = |version: &str, newer_waiting| Shelf {
            version: Version::parse(version).unwrap(),
            fixtures: 897,
            newer_waiting,
        };
        let current = shelf_line(&shelf("2026.12.02", false));
        assert_eq!(current, "Library updated 2 Dec · 897 fixtures");
        // A second release on a day is the same day.
        assert_eq!(shelf_line(&shelf("2026.12.02.3", false)), current);
        // A downloaded library is said instead, and no longer than the date.
        let waiting = shelf_line(&shelf("2026.12.02", true));
        assert!(waiting != current && waiting.len() <= current.len());
        // A month no calendar has still names the library.
        assert!(shelf_line(&shelf("2026.13.02", false)).contains("2026.13.02"));
    }

    fn library() -> FixtureLibrary {
        let mut library = FixtureLibrary::new("Search");
        library.set_query(String::new());
        library
    }

    #[test]
    fn a_page_is_asked_for_once_while_it_flies() {
        let mut library = library();
        assert_eq!(library.next_page(), Some((String::new(), 0, 0)));
        assert_eq!(library.next_page(), None);
        library.landed(library.generation(), page(PAGE));
        assert_eq!(library.next_page(), Some((String::new(), PAGE, 0)));
    }

    #[test]
    fn a_short_page_ends_the_list() {
        let mut library = library();
        library.next_page();
        library.landed(library.generation(), page(PAGE - 1));
        assert_eq!(library.next_page(), None);
        assert_eq!(library.entries().len(), PAGE - 1);
    }

    #[test]
    fn a_full_page_of_packages_keeps_the_list_going_until_a_short_one() {
        let mut library = library();
        library.next_page();
        library.landed(library.generation(), Ok((fixtures(1), packages(PAGE))));
        assert_eq!(library.next_page(), Some((String::new(), 1, PAGE)));
        library.landed(library.generation(), Ok((Vec::new(), packages(1))));
        assert_eq!(library.next_page(), None);
        assert_eq!(library.packages().len(), PAGE + 1);
        library.set_query("aeco".into());
        assert!(library.packages().is_empty());
    }

    #[test]
    fn an_imported_list_stands_until_the_next_search() {
        let mut library = library();
        library.next_page();
        let searching = library.generation();
        library.show(fixtures(2));
        // A page still flying for the search it replaced is dropped.
        library.landed(searching, page(PAGE));
        assert_eq!(library.entries().len(), 2);
        assert_eq!(library.next_page(), None);
        library.set_query("aeco".into());
        assert_eq!(library.next_page(), Some(("aeco".into(), 0, 0)));
    }

    #[test]
    fn a_new_query_drops_the_old_page_and_asks_afresh() {
        let mut library = library();
        library.next_page();
        let old = library.generation();
        library.set_query("aeco".into());
        assert_eq!(library.next_page(), Some(("aeco".into(), 0, 0)));
        library.landed(old, page(PAGE));
        assert!(library.entries().is_empty());
    }
}
