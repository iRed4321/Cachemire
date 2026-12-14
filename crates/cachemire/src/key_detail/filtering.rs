//! The smart box's search (badges, case-sensitivity) and its JSON path filter:
//! each re-renders what's loaded under them, off the UI thread.

use crate::error::Localize;
use std::sync::atomic::Ordering;

use crate::t;
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::{BadgeData, KeyPanel, KeyTree, MainWindow, SearchScope};
use cachemire_core::json_path::JsonPath;

use super::load::LoadRequest;
use super::scroll::{ScrollPos, current_expanded_fields, disarm_scroll};
use super::value_list::{build_all_values_table, filter_fields, filter_status, parse_filter};
use super::{AppliedPath, Ctx, MAX_BADGES, current_search_filter};

impl Ctx {
    /// Re-renders the value list from the loaded `current` fields under the search
    /// bar's badges and case-sensitivity, without refetching; runs off the UI thread
    /// like `load_key`. Called when a badge is added or removed or the case toggle flips.
    pub(super) fn on_search_changed(&self) {
        let Some(window) = self.weak.upgrade() else { return };
        let filter = current_search_filter(&window);
        // a snapshot of the pointers, so the lock isn't held while building; the
        // expanded set is read off the window, since this doesn't touch which rows are open
        let (fields, epoch, changes) = {
            let mut content = self.shared.content.lock();
            content.search = filter.clone();
            (content.current.clone(), content.epoch, content.changes)
        };
        let expanded = current_expanded_fields(&window);
        let ctx = self.clone();
        let built_filter = filter.clone();
        let build = move || build_all_values_table(&fields, &built_filter, &expanded);
        crate::app::spawn_blocking(&self.rt, build, move |_, window, built| {
            let (av_field_chars, av_rows) = match built {
                Ok(built) => built,
                Err(e) => return tracing::error!("building the rows under the search failed: {e}"),
            };
            // other contents, or newer badges, are shown since: their own rebuild has the last word
            if !ctx.shared.shows(epoch) || current_search_filter(window) != filter {
                return;
            }
            // the rows changed while building (a page landed, say): built again from them
            if ctx.shared.content.lock().changes != changes {
                ctx.on_search_changed();
                return;
            }
            window.global::<KeyPanel>().set_all_values_field_chars(av_field_chars);
            window.global::<KeyPanel>().set_all_values_rows(ModelRc::new(VecModel::from(av_rows)));
        });
        // the table view, if that's what's shown, needs the same badges applied
        self.show_view(&window, None);
        // a hash not fully loaded yet: keep paging through the rest of it now
        // that there's something (still) to search for
        self.kick_off_scan_if_active();
    }

    /// Adds a badge searching `scope` for `words` (one term, spaces included) and empties the
    /// smart box; a badge already there isn't added twice, and past [`MAX_BADGES`] none is (said so).
    pub(super) fn add_badge(&self, scope: SearchScope, words: &str) {
        let Some(window) = self.weak.upgrade() else { return };
        let panel = window.global::<KeyPanel>();
        let text = words.trim();
        if text.is_empty() {
            return;
        }
        let mut badges: Vec<BadgeData> = panel.get_filter_badges().iter().collect();
        if badges.iter().any(|b| b.scope == scope && b.text.as_str() == text) {
            panel.set_filter_query("".into());
            return;
        }
        if badges.len() >= MAX_BADGES {
            panel.set_filter_limit_message(t!("Remove a badge first (5 max)").as_ref().into());
            return;
        }
        panel.set_filter_query("".into());
        badges.push(BadgeData { text: text.into(), scope });
        panel.set_filter_badges(ModelRc::new(VecModel::from(badges)));
        panel.set_filter_limit_message("".into());
        self.on_search_changed();
    }

    /// A badge's × was clicked: drops it and re-renders.
    pub(super) fn on_filter_badge_removed(&self, text: &str, scope: SearchScope) {
        let Some(window) = self.weak.upgrade() else { return };
        let badges: Vec<BadgeData> =
            window.global::<KeyPanel>().get_filter_badges().iter().filter(|b| !(b.scope == scope && b.text.as_str() == text)).collect();
        window.global::<KeyPanel>().set_filter_badges(ModelRc::new(VecModel::from(badges)));
        window.global::<KeyPanel>().set_filter_limit_message("".into());
        self.on_search_changed();
    }

    /// Applies `json-filter`'s path to the loaded fields (off the UI thread) and swaps
    /// what both views show. A path that doesn't parse is reported under the header
    /// and leaves the display as it was; a key still loading is loaded again under it.
    pub(super) fn on_json_filter_submitted(&self) {
        let Some(window) = self.weak.upgrade() else { return };
        let path = match parse_filter(&window.global::<KeyPanel>().get_json_filter()) {
            Ok(path) => path,
            Err(error) => {
                window.global::<KeyPanel>().set_json_filter_error(error.localized().into());
                return;
            }
        };
        window.global::<KeyPanel>().set_json_filter_error("".into());
        let loading = window.global::<KeyTree>().get_loading_key().to_string();
        if !loading.is_empty() {
            return self.load_key(LoadRequest { key: loading, scroll: ScrollPos::default(), reuse: false, announce: false });
        }
        self.filter_by_path(&window, path);
    }

    /// Filters the loaded fields with `path` and shows them; done again if pages
    /// landed (or rows were dropped) while it ran.
    fn filter_by_path(&self, window: &MainWindow, path: Option<JsonPath>) {
        let filter = current_search_filter(window);
        let epoch = self.shared.view_epoch.fetch_add(1, Ordering::Relaxed) + 1;
        let (loaded, changes) = {
            let content = self.shared.content.lock();
            (content.loaded.clone(), content.changes)
        };
        let expanded = current_expanded_fields(window);
        let ctx = self.clone();
        let build = move || {
            let (fields, matches) = filter_fields(&loaded, path.as_ref());
            let status = filter_status(path.as_ref(), matches, fields.len());
            let (av_field_chars, av_rows) = build_all_values_table(&fields, &filter, &expanded);
            (fields, matches, path, status, av_field_chars, av_rows)
        };
        crate::app::spawn_blocking(&self.rt, build, move |_, window, built| {
            let shared = &ctx.shared;
            if shared.view_epoch.load(Ordering::Relaxed) != epoch {
                return;
            }
            // reported under the header like a path that doesn't parse: the display stays
            let (fields, matches, path, status, av_field_chars, av_rows) = match built {
                Ok(built) => built,
                Err(e) => {
                    tracing::error!("applying the path filter failed: {e}");
                    return window.global::<KeyPanel>().set_json_filter_error(e.localized().into());
                }
            };
            if shared.content.lock().changes != changes {
                return ctx.filter_by_path(window, path);
            }
            // a jump armed for the previous contents must not fire on these
            disarm_scroll(window);
            {
                let mut content = shared.content.lock();
                content.epoch = epoch;
                content.current = fields;
                content.path = AppliedPath { path, matches };
                // the cached renderings are of the previous contents
                shared.pretty_cache.lock().clear();
            }
            window.global::<KeyPanel>().set_json_filter_status(status.into());
            window.global::<KeyPanel>().set_all_values_field_chars(av_field_chars);
            window.global::<KeyPanel>().set_all_values_rows(ModelRc::new(VecModel::from(av_rows)));
            ctx.show_view(window, None);
            // a hash not fully loaded yet: keep paging through the rest of it
            // now that the path filter might match further into it
            ctx.kick_off_scan_if_active();
        });
    }
}
