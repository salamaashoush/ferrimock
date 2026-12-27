//! What a list says about its own pages, and what a client may ask of it.
//!
//! A document names these fields and does not say what they mean: `has_more`
//! is a boolean to it and `next_cursor` a string. Filled in from their type
//! alone they send a client to a page that does not exist, or round and round,
//! so the names that APIs agree on are read here and answered from the page.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use lean_string::LeanString;
use serde_json::{Map as JsonMap, Value as JsonValue};
use std::sync::Arc;

use super::answer::QueryMap;
use crate::core::world::model::ValueSpec;
use crate::profile::ConsolidationProfile;
use crate::spec::infer::openapi::document::{
    OperationTable, Property, SchemaKind, SchemaNode, SchemaRef,
};
use crate::spec::infer::openapi::schema::{Lens, value_spec_of};

/// Query parameter names that page a list, when the profile names none.
const LIMIT_NAMES: [&str; 9] = [
    "limit",
    "per_page",
    "perPage",
    "page_size",
    "pageSize",
    "first",
    "count",
    "take",
    "max_results",
];
const OFFSET_NAMES: [&str; 4] = ["offset", "skip", "start", "from"];
const PAGE_NAMES: [&str; 3] = ["page", "page_number", "pageNumber"];
const CURSOR_NAMES: [&str; 10] = [
    "cursor",
    "after",
    "starting_after",
    "page_token",
    "pageToken",
    "next_token",
    "nextToken",
    "continuation",
    "marker",
    "next_cursor",
];
const SORT_NAMES: [&str; 4] = ["sort", "sort_by", "order_by", "orderBy"];

/// Envelope field names holding the size of the whole collection.
const TOTAL_NAMES: [&str; 9] = [
    "total",
    "total_count",
    "totalCount",
    "total_items",
    "totalItems",
    "total_results",
    "totalResults",
    "count",
    "size",
];
const PAGES_NAMES: [&str; 6] = [
    "pages",
    "total_pages",
    "totalPages",
    "page_count",
    "pageCount",
    "last_page",
];
const MORE_NAMES: [&str; 6] = [
    "has_more",
    "hasMore",
    "has_next",
    "hasNext",
    "has_next_page",
    "hasNextPage",
];
const BEFORE_NAMES: [&str; 6] = [
    "has_previous",
    "hasPrevious",
    "has_prev",
    "hasPrev",
    "has_previous_page",
    "hasPreviousPage",
];
const NEXT_NAMES: [&str; 13] = [
    "next",
    "next_url",
    "nextUrl",
    "next_page_url",
    "next_link",
    "nextLink",
    "next_page",
    "nextPage",
    "next_offset",
    "nextOffset",
    "next_cursor",
    "nextCursor",
    "next_page_token",
];
const NEXT_TOKEN_NAMES: [&str; 6] = [
    "nextPageToken",
    "next_token",
    "nextToken",
    "end_cursor",
    "endCursor",
    "next_marker",
];
const PREVIOUS_NAMES: [&str; 8] = [
    "prev",
    "previous",
    "prev_url",
    "previous_url",
    "prev_page_url",
    "previousLink",
    "prev_page",
    "previous_page",
];

/// What one property of a list envelope holds.
#[derive(Debug, Clone)]
pub enum EnvelopeSlot {
    Records,
    Total,
    Limit,
    Offset,
    Page,
    Pages,
    HasMore,
    HasPrevious,
    /// Where the page after this one is, or the one before it.
    Neighbour {
        after: bool,
        written: Written,
    },
    /// An object with such fields in it, such as `meta` or `pagination`.
    Nested(Vec<(LeanString, EnvelopeSlot)>),
    /// Anything else the envelope declared, generated from its shape.
    Declared(Arc<ValueSpec>),
}

/// How an API writes where a page is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Written {
    /// The URL to ask next.
    Link,
    /// A string that means something to the server only.
    Cursor,
    /// The number of the page.
    Page,
    /// How many records come before it.
    Offset,
}

/// The query parameters a list understands.
#[derive(Debug, Default, Clone)]
pub struct Pagination {
    pub limit: Vec<LeanString>,
    pub offset: Vec<LeanString>,
    pub page: Vec<LeanString>,
    pub cursor: Vec<LeanString>,
    pub sort: Vec<LeanString>,
}

impl Pagination {
    /// The names a profile has for them, and then the ones that are usual.
    #[must_use]
    pub fn of(profile: &dyn ConsolidationProfile) -> Self {
        let dialect = profile.pagination_dialect();
        let names = |declared: Option<&Vec<String>>, built_in: &[&str]| -> Vec<LeanString> {
            // The profile's names go first: an API that calls its cursor
            // `continuation` is understood without the engine having to guess, and
            // the built-ins stay as a fallback rather than a competitor.
            let mut names: Vec<LeanString> = declared
                .into_iter()
                .flatten()
                .map(|name| LeanString::from(name.as_str()))
                .collect();
            names.extend(built_in.iter().copied().map(LeanString::from));
            names
        };

        Self {
            limit: names(dialect.map(|d| &d.limit), &LIMIT_NAMES),
            offset: names(dialect.map(|d| &d.offset), &OFFSET_NAMES),
            page: names(None, &PAGE_NAMES),
            cursor: names(None, &CURSOR_NAMES),
            sort: names(None, &SORT_NAMES),
        }
    }

    pub(super) fn value_of<'a>(names: &[LeanString], query: &'a QueryMap) -> Option<&'a str> {
        names
            .iter()
            .find_map(|name| query.get(name.as_str()).map(String::as_str))
    }

    /// Whether a parameter of that name turns pages or says how long they are.
    #[must_use]
    pub fn pages_by(&self, name: &str) -> bool {
        [&self.limit, &self.offset, &self.page, &self.cursor]
            .into_iter()
            .flatten()
            .any(|known| known == name)
    }

    #[must_use]
    pub fn limits_by(&self, name: &str) -> bool {
        self.limit.iter().any(|known| known == name)
    }
}

/// The page that was answered, among all there are.
#[derive(Debug, Clone, Copy)]
pub struct PageView<'a> {
    pub total: usize,
    pub skip: usize,
    /// How many records a page has. `None` where all are on one.
    pub limit: Option<usize>,
    pub shown: usize,
    pub path: &'a str,
    pub query: &'a QueryMap,
    pub names: &'a Pagination,
}

impl PageView<'_> {
    fn per_page(&self) -> usize {
        self.limit.unwrap_or(self.total).max(1)
    }

    pub fn has_more(&self) -> bool {
        self.shown > 0 && self.skip.saturating_add(self.shown) < self.total
    }

    fn neighbour(&self, after: bool, written: Written) -> JsonValue {
        let skip = if after {
            if !self.has_more() {
                return JsonValue::Null;
            }
            self.skip + self.shown
        } else {
            if self.skip == 0 {
                return JsonValue::Null;
            }
            self.skip.saturating_sub(self.per_page())
        };
        match written {
            Written::Offset => skip.into(),
            Written::Page => (skip / self.per_page() + 1).into(),
            Written::Cursor => cursor_at(skip).into(),
            Written::Link => self.link_to(skip).into(),
        }
    }

    /// The URL that was asked, for another page.
    pub fn link_to(&self, skip: usize) -> String {
        fn named<'a>(names: &'a [LeanString], query: &QueryMap) -> Option<&'a str> {
            names
                .iter()
                .map(LeanString::as_str)
                .find(|name| query.contains_key(*name))
        }
        let (turned_by, there) = if let Some(name) = named(&self.names.offset, self.query) {
            (name, skip.to_string())
        } else if let Some(name) = named(&self.names.cursor, self.query) {
            (name, cursor_at(skip))
        } else {
            let name = named(&self.names.page, self.query).unwrap_or("page");
            (name, (skip / self.per_page() + 1).to_string())
        };
        let mut asked: Vec<(&str, &str)> = self
            .query
            .iter()
            .filter(|(name, _)| name.as_str() != turned_by)
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        asked.push((turned_by, &there));
        asked.sort_unstable();
        let asked: Vec<String> = asked
            .into_iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        format!("{}?{}", self.path, asked.join("&"))
    }
}

/// A cursor for the page that starts after `skip` records.
fn cursor_at(skip: usize) -> String {
    URL_SAFE_NO_PAD.encode(format!("at:{skip}"))
}

/// Where a cursor that a list was answered with points.
#[must_use]
pub fn position_in(cursor: &str) -> Option<usize> {
    let held = URL_SAFE_NO_PAD.decode(cursor).ok()?;
    std::str::from_utf8(&held)
        .ok()?
        .strip_prefix("at:")?
        .parse()
        .ok()
}

/// What each property of a list's response object holds.
#[must_use]
pub fn envelope_of(
    table: &OperationTable,
    schema: &SchemaRef,
    payload_field: Option<&LeanString>,
    lens: &Lens<'_>,
) -> Vec<(LeanString, EnvelopeSlot)> {
    let Some(payload_field) = payload_field else {
        return Vec::new();
    };
    let Some(node) = table.schemas.effective(schema) else {
        return Vec::new();
    };
    if node.effective_kind() != SchemaKind::Object {
        return Vec::new();
    }

    node.properties
        .iter()
        .map(|property| {
            let slot = if property.name == *payload_field {
                EnvelopeSlot::Records
            } else {
                slot_of(table, property, lens, true)
            };
            (property.name.clone(), slot)
        })
        .collect()
}

fn slot_of(
    table: &OperationTable,
    property: &Property,
    lens: &Lens<'_>,
    outermost: bool,
) -> EnvelopeSlot {
    let node = table.schemas.effective(&property.schema);
    let kind = node
        .as_ref()
        .map_or(SchemaKind::Any, |node| node.effective_kind());
    let is = |names: &[&str]| {
        names
            .iter()
            .any(|name| property.name.eq_ignore_ascii_case(name))
    };
    let is_number = matches!(
        kind,
        SchemaKind::Integer | SchemaKind::Number | SchemaKind::Any
    );
    let is_flag = matches!(kind, SchemaKind::Boolean | SchemaKind::Any);
    let turned = |after: bool| {
        let written = match kind {
            SchemaKind::Integer | SchemaKind::Number if is(&["next_offset", "nextOffset"]) => {
                Written::Offset
            }
            SchemaKind::Integer | SchemaKind::Number => Written::Page,
            _ if is_link(&property.name, node.as_deref()) => Written::Link,
            _ => Written::Cursor,
        };
        EnvelopeSlot::Neighbour { after, written }
    };

    if is_number && is(&TOTAL_NAMES) {
        EnvelopeSlot::Total
    } else if is_number && is(&LIMIT_NAMES) {
        EnvelopeSlot::Limit
    } else if is_number && is(&OFFSET_NAMES) {
        EnvelopeSlot::Offset
    } else if is_number && (is(&PAGE_NAMES) || is(&["current_page", "currentPage"])) {
        EnvelopeSlot::Page
    } else if is_number && is(&PAGES_NAMES) {
        EnvelopeSlot::Pages
    } else if is_flag && is(&MORE_NAMES) {
        EnvelopeSlot::HasMore
    } else if is_flag && is(&BEFORE_NAMES) {
        EnvelopeSlot::HasPrevious
    } else if (is_number || kind == SchemaKind::String)
        && (is(&NEXT_NAMES) || is(&NEXT_TOKEN_NAMES))
    {
        turned(true)
    } else if (is_number || kind == SchemaKind::String) && is(&PREVIOUS_NAMES) {
        turned(false)
    } else if let Some(node) = node.filter(|node| outermost && !node.properties.is_empty()) {
        let inner: Vec<(LeanString, EnvelopeSlot)> = node
            .properties
            .iter()
            .map(|inner| (inner.name.clone(), slot_of(table, inner, lens, false)))
            .collect();
        if inner
            .iter()
            .all(|(_, slot)| matches!(slot, EnvelopeSlot::Declared(_)))
        {
            declared(property, lens)
        } else {
            EnvelopeSlot::Nested(inner)
        }
    } else {
        declared(property, lens)
    }
}

fn declared(property: &Property, lens: &Lens<'_>) -> EnvelopeSlot {
    EnvelopeSlot::Declared(Arc::new(value_spec_of(
        lens,
        &property.schema,
        property.name.as_str(),
        "envelope",
    )))
}

/// Whether a field that says where the next page is has its URL.
fn is_link(name: &str, node: Option<&SchemaNode>) -> bool {
    let name = name.to_ascii_lowercase();
    if name.contains("cursor") || name.contains("token") || name.contains("marker") {
        return false;
    }
    let format = node.and_then(|node| node.format.as_deref());
    name.contains("url")
        || name.contains("link")
        || format.is_some_and(|format| format.starts_with("uri") || format == "url")
        || node.is_some_and(|node| {
            node.examples
                .iter()
                .filter_map(JsonValue::as_str)
                .any(|example| example.contains('/'))
        })
        || (matches!(name.as_str(), "next" | "prev" | "previous") && format.is_none())
}

/// Write the envelope around the records of a page.
///
/// `invent` makes the value of a field that says nothing about pages.
pub fn wrap(
    slots: &[(LeanString, EnvelopeSlot)],
    records: &mut Option<Vec<JsonValue>>,
    view: &PageView<'_>,
    invent: &dyn Fn(&str, &ValueSpec) -> JsonValue,
) -> JsonMap<String, JsonValue> {
    let mut wrapper = JsonMap::new();
    for (name, slot) in slots {
        let value = match slot {
            EnvelopeSlot::Records => JsonValue::Array(records.take().unwrap_or_default()),
            EnvelopeSlot::Total => view.total.into(),
            EnvelopeSlot::Limit => view.per_page().into(),
            EnvelopeSlot::Offset => view.skip.into(),
            EnvelopeSlot::Page => (view.skip / view.per_page() + 1).into(),
            EnvelopeSlot::Pages => view.total.div_ceil(view.per_page()).into(),
            EnvelopeSlot::HasMore => view.has_more().into(),
            EnvelopeSlot::HasPrevious => (view.skip > 0).into(),
            EnvelopeSlot::Neighbour { after, written } => view.neighbour(*after, *written),
            EnvelopeSlot::Nested(inner) => JsonValue::Object(wrap(inner, records, view, invent)),
            EnvelopeSlot::Declared(spec) => invent(name.as_str(), spec),
        };
        wrapper.insert(name.to_string(), value);
    }
    wrapper
}
