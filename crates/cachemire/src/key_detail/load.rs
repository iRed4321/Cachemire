//! Loading a key into the panel: fetched (or reused from what was fetched),
//! filtered, rendered off the UI thread, then shown and scrolled into place.

use crate::error::Localize;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::t;
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::{AllValuesRowData, KeyPanel, KeyTree};
use cachemire_core::error::{Error, NotFound};
use cachemire_core::explorer::{self, KeyDetails};
use cachemire_core::key_name::KeyName;
use cachemire_core::redis_value_type::RedisValueType;

use super::field::{Fields, PrettyRenderings, build_fields, single_value_field};
use super::formats::{ShowFormat, paragraphs_for};
use super::paging::holds_field;
use super::scroll::{ScrollPos, arm_all_scroll, current_expanded_fields, disarm_scroll};
use super::table::clear_table;
use super::value_list::{build_all_values_table, filter_fields, filter_status, meta_text, parse_filter};
use super::{
    AppliedPath, Ctx, FetchedKey, HASH_PAGE_SIZE, KeyDetailShared, KeyView, MAX_ITEMS, PanelContent, current_search_filter, show_key_name,
};

/// A `load_key` call: what to show and how.
pub(super) struct LoadRequest {
    pub(super) key: String,
    pub(super) scroll: ScrollPos,
    /// Show what was fetched last time if there is any; otherwise (and always
    /// when this is false) the key is fetched from the server.
    pub(super) reuse: bool,
    /// The "Refreshed" toast confirms this load once shown (the refresh button).
    pub(super) announce: bool,
}

impl Ctx {
    /// Shows the requested key in the panel; once it is shown it is scrolled to
    /// its requested position. See [`LoadRequest`].
    pub(super) fn load_key(&self, request: LoadRequest) {
        let LoadRequest { key, scroll, reuse, announce } = request;
        let ctx = self.clone();
        let weak = &self.weak;
        let KeyDetailShared { content, view_epoch, fetched, suggester, new_keys, .. } = self.shared.clone();
        let epoch = view_epoch.fetch_add(1, Ordering::Relaxed) + 1;
        let cache_slot = (weak.upgrade().map(|w| w.connection_id().to_string()).unwrap_or_default(), key.clone());
        // a field asked for (a hit of a search tab): the page holding it is the one loaded
        let focus = weak.upgrade().and_then(|w| {
            let scroll = w.global::<crate::KeyScroll>();
            scroll.get_reveal_pending().then(|| scroll.get_reveal_field().to_string())
        });
        let descending = weak.upgrade().is_some_and(|w| w.global::<KeyPanel>().get_sort_descending());
        let is_new = new_keys.lock().contains(&cache_slot);
        let cached = if reuse { fetched.lock().get(&cache_slot).cloned() } else { None };
        let cached = cached.filter(|fetch| {
            (fetch.all_names.is_none() || fetch.descending == descending) && focus.as_ref().is_none_or(|f| holds_field(fetch, f))
        });

        // read on the UI thread, before spawning: on a tab switch `tabs/mod.rs`
        // writes the target tab's saved filter/expanded fields into these
        // properties just before calling us, so this is that tab's own state.
        let (filter, path, expanded, format) = weak
            .upgrade()
            .map(|window| {
                // flags this key as in flight so the keyspace tree can spin its
                // row; cleared in the completion closure below
                window.global::<KeyTree>().set_loading_key(key.as_str().into());
                // nothing shown yet: the header carries the key's name while it loads
                if !window.global::<KeyPanel>().get_loaded() {
                    show_key_name(&window, &key);
                }
                // the filter bar's path comes along (the tab's own, restored just
                // like the two filters)
                let path = match parse_filter(&window.global::<KeyPanel>().get_json_filter()) {
                    Ok(path) => {
                        window.global::<KeyPanel>().set_json_filter_error("".into());
                        path
                    }
                    Err(error) => {
                        window.global::<KeyPanel>().set_json_filter_error(error.localized().into());
                        None
                    }
                };
                let format = ShowFormat::from_index(window.global::<crate::ExportPrefs>().get_format());
                (current_search_filter(&window), path, current_expanded_fields(&window), format)
            })
            .unwrap_or_default();
        content.lock().search = filter.clone();
        let applied = path.clone();

        let (state, asked, read_slot) = (ctx.state.clone(), key.clone(), cache_slot.clone());
        let load = async move {
            // Ok: what was fetched before, reused; Err: what was just read, to build it from
            let reused_or_read = match cached {
                Some(fetch) => Ok(Ok(fetch)),
                None => explorer::get_key_details(
                    &state,
                    Some(&read_slot.0),
                    &KeyName::from_id(&asked),
                    MAX_ITEMS,
                    HASH_PAGE_SIZE,
                    focus.as_deref(),
                    descending,
                )
                .await
                .or_else(|e| match e {
                    // a key made in the app, which Redis holds once its first field is written
                    Error::NotFound(NotFound::Key) if is_new => Ok(KeyDetails::empty_hash()),
                    e => Err(e),
                })
                .map(Err),
            };

            // parsing, coloring and pretty-printing every field scales with the field
            // count, so it all happens on a blocking thread rather than in the event-loop
            // closure below, which only wraps models and sets properties
            tokio::task::spawn_blocking(move || {
                // what was just read goes into the cache once shown: a page of what was
                // shown before, landing meanwhile, still goes into the old entry
                let mut read = None;
                let fetch = reused_or_read.map(|got| {
                    got.unwrap_or_else(|details| {
                        let fetch = fetched_key(details, descending);
                        read = Some(fetch.clone());
                        fetch
                    })
                });
                fetch.map(|FetchedKey { key_type, meta, fields, editable, .. }| {
                    let (shown, matches) = filter_fields(&fields, path.as_ref());
                    let status = filter_status(path.as_ref(), matches, shown.len());
                    // rows about to reopen (`expanded`) get pretty text rendered here, so a
                    // restored row doesn't flash "Formatting..." then grow
                    let mut renderings = PrettyRenderings::default();
                    for f in shown.iter().filter(|f| expanded.contains(&f.name)) {
                        renderings.get_or_insert_with(&f.name, format, || paragraphs_for(f, format));
                    }
                    let (av_field_chars, av_rows) = build_all_values_table(&shown, &filter, &expanded);

                    (read, key_type, meta, fields, editable, shown, matches, status, av_field_chars, av_rows, renderings)
                })
            })
            .await
            .map_err(Error::from)
            .flatten()
        };
        let task = crate::app::spawn(&self.rt, load, move |_, window, prepared| {
            let prepared = prepared.flatten();
            // only clear our own flag: a newer load for another key may have
            // replaced it in the meantime, and that one is still in flight
            if window.global::<KeyTree>().get_loading_key().as_str() == key {
                window.global::<KeyTree>().set_loading_key("".into());
            }
            // a newer load (or a filter applied since) has taken over
            if view_epoch.load(Ordering::Relaxed) != epoch {
                return;
            }
            match prepared {
                Ok((read, key_type, meta, fields, editable, shown, matches, status, av_field_chars, av_rows, renderings)) => {
                    if let Some(read) = read {
                        fetched.lock().insert(cache_slot, read);
                    }
                    let badge = key_type.as_ref().map(|t| t.as_str().to_uppercase()).unwrap_or_default();
                    window.global::<KeyPanel>().set_badge(badge.into());
                    window.global::<KeyPanel>().set_editable(editable && !window.global::<crate::ConnectionState>().get_read_only());
                    window.global::<KeyPanel>().set_loaded(true);
                    show_key_name(window, &key);
                    window.global::<KeyPanel>().set_meta(meta.into());
                    window.global::<KeyPanel>().set_json_filter_status(status.into());

                    // the view that shows this content takes the jump when the content
                    // reaches it: the value list right here, the table once it is built
                    disarm_scroll(window);
                    if window.global::<KeyPanel>().get_view() == KeyView::Fields {
                        arm_all_scroll(window, scroll);
                    }
                    // a row asked for (a click on a hit of a search tab): where it is
                    // among these rows, so the list builds up to it and scrolls there
                    {
                        let scroll = window.global::<crate::KeyScroll>();
                        if scroll.get_reveal_pending() {
                            let field = scroll.get_reveal_field();
                            let index = av_rows.iter().position(|row| row.field == field);
                            scroll.set_reveal_index(index.map_or(-1, |i| i as i32));
                            scroll.set_reveal_pending(index.is_some());
                        }
                    }
                    window.global::<KeyPanel>().set_all_values_field_chars(av_field_chars);
                    window.global::<KeyPanel>().set_all_values_rows(ModelRc::new(VecModel::from(av_rows)));

                    let path = AppliedPath { path: applied, matches };
                    let next =
                        PanelContent { epoch, key: key.clone(), key_type, loaded: fields, current: shown, path, ..PanelContent::default() };
                    ctx.shared.install(next, renderings);
                    suggester.forget();
                    ctx.shared.table_edited.store(false, Ordering::Relaxed);
                    ctx.show_view(window, Some(scroll));
                    // a tab restored with an active search and a hash not
                    // fully loaded yet: keep paging through the rest of it
                    ctx.kick_off_scan_if_active();
                    if announce {
                        crate::toast::show_refreshed(window);
                    }
                }
                Err(e) => {
                    disarm_scroll(window);
                    window.global::<KeyPanel>().set_badge("".into());
                    window.global::<KeyPanel>().set_loaded(false);
                    window.global::<KeyPanel>().set_editable(false);
                    show_key_name(window, &key);
                    window.global::<KeyPanel>().set_meta("".into());
                    crate::notifications::failed(t!("Couldn't load %{key}", key = KeyName::display_id(&key)), e.localized());
                    window.global::<KeyPanel>().set_all_values_field_chars(8);
                    window.global::<KeyPanel>().set_all_values_rows(ModelRc::new(VecModel::from(Vec::<AllValuesRowData>::new())));
                    window.global::<KeyPanel>().set_json_filter_status("".into());
                    ctx.shared.install(PanelContent { epoch, key: key.clone(), ..PanelContent::default() }, PrettyRenderings::default());
                    suggester.forget();
                    clear_table(window);
                }
            }
        });
        if let Some(previous) = self.shared.load_task.lock().replace(task) {
            previous.abort();
        }
    }
}

/// What the panel keeps of a key just read: its fields (a hash's first page of them), its
/// type's badge and the meta line.
fn fetched_key(details: KeyDetails, descending: bool) -> FetchedKey {
    let mut all_names = details.all_field_names.map(Arc::new);
    let fields: Fields = if details.key_type == RedisValueType::Hash {
        let names = all_names.as_deref().map(Vec::as_slice).unwrap_or_default();
        let page = names[details.page_start.min(names.len())..(details.page_start + HASH_PAGE_SIZE).min(names.len())].to_vec();
        let fields = build_fields(details.value, details.oversized, &details.binary_fields, &page);
        if let Some(names) = all_names.as_mut() {
            super::paging::drop_vanished(names, &page, &fields);
        }
        fields
    } else {
        vec![Arc::new(single_value_field(details.value, details.binary_value))]
    };
    // a hash's true field count is known from the start (`HLEN`), so
    // it's never marked truncated: the rest just hasn't been paged in yet
    let mut fetch = FetchedKey {
        key_type: Some(details.key_type.clone()),
        meta: String::new(),
        fields,
        all_names,
        start: details.page_start,
        field_count: details.field_count,
        ttl: details.ttl,
        names_cursor: details.names_cursor,
        descending,
        editable: details.key_type == RedisValueType::Hash || (details.key_type == RedisValueType::String && !details.truncated),
        truncated: details.key_type != RedisValueType::Hash && details.truncated,
    };
    fetch.meta = if details.key_type == RedisValueType::Hash {
        fetch.hash_meta()
    } else {
        meta_text(&details.key_type, details.ttl, fetch.fields.len(), details.truncated, None)
    };
    fetch
}
