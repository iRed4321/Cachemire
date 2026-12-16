//! What the tabs that aren't keys (searches, queries) share: ids numbered under a prefix of
//! their kind, the text of their box, which one is shown, and their run stopped on closing.

use rustc_hash::FxHashMap;

use crate::latest::Latest;

/// A tab of a [`SpecialTabs`] set.
pub trait SpecialTab {
    /// the text of its box, as of when it was last left
    fn text(&self) -> &str;
    fn text_mut(&mut self) -> &mut String;
    /// its work, stopped when the tab closes
    fn run(&self) -> &Latest;
}

/// Every tab of one kind, by id, and which one is shown.
pub struct SpecialTabs<T> {
    prefix: &'static str,
    tabs: FxHashMap<String, T>,
    last_id: u64,
    shown: Option<String>,
}

impl<T: SpecialTab> SpecialTabs<T> {
    /// No tab yet; their ids will start with `prefix`.
    pub fn new(prefix: &'static str) -> Self {
        Self { prefix, tabs: FxHashMap::default(), last_id: 0, shown: None }
    }

    /// Adds `tab`; returns its id.
    pub fn create(&mut self, tab: T) -> String {
        self.last_id += 1;
        let id = format!("{}{}", self.prefix, self.last_id);
        self.tabs.insert(id.clone(), tab);
        id
    }

    pub fn get(&self, id: &str) -> Option<&T> {
        self.tabs.get(id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut T> {
        self.tabs.get_mut(id)
    }

    /// What tab `id`'s box holds, as of when it was last left.
    pub fn text(&self, id: &str) -> Option<&str> {
        self.tabs.get(id).map(T::text)
    }

    /// Keeps `text`, what the shown box holds, as tab `id`'s.
    pub fn keep_text(&mut self, id: &str, text: String) {
        if let Some(tab) = self.tabs.get_mut(id) {
            *tab.text_mut() = text;
        }
    }

    pub fn set_shown(&mut self, id: &str) {
        self.shown = Some(id.to_string());
    }

    pub fn is_shown(&self, id: &str) -> bool {
        self.shown.as_deref() == Some(id)
    }

    /// The id of the tab shown, if one of these is.
    pub fn shown_id(&self) -> Option<String> {
        self.shown.clone()
    }

    pub fn shown(&self) -> Option<&T> {
        self.shown.as_ref().and_then(|id| self.tabs.get(id))
    }

    /// Tab `id` is no longer shown.
    pub fn hide(&mut self, id: &str) {
        if self.is_shown(id) {
            self.shown = None;
        }
    }

    /// Tab `id` is closed: its run stops and it goes.
    pub fn forget(&mut self, id: &str) {
        if let Some(tab) = self.tabs.remove(id) {
            tab.run().stop();
        }
        self.hide(id);
    }
}
