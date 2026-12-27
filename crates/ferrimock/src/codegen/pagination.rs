//! Pagination template generation
//!
//! This module handles generation of pagination-related templates including
//! preambles, field generation, and URL construction for offset, cursor, and page-based pagination.

use super::helpers::key;
use super::types::{PaginationInfo, PaginationType, access};
use rustc_hash::FxHashSet;
use std::fmt::Write;

/// What separates the page number inside a generated cursor.
///
/// A marker is opaque to the client -- it hands back whatever it was given --
/// so the page it stands for is written into it. That is what lets the next
/// answer be decided by the request instead of by state on the server.
const CURSOR_MARK: &str = "_";

/// A number the client asks for: `query.page`, or what it is without.
fn asked(name: &str, param: Option<&str>, usual: usize) -> String {
    let lookup = access(param.unwrap_or(name));
    format!("{{%- set {name} = query{lookup} | default(value=\"{usual}\") | int -%}}\n")
}

fn limit_of(pagination: &PaginationInfo) -> String {
    let param = pagination.limit_param.as_deref();
    let param = param.or(pagination.limit_field.as_deref());
    let usual = match pagination.page_size {
        0 => 20,
        size => size,
    };
    asked("limit", param, usual)
}

fn total_of(pagination: &PaginationInfo, storage_path: &str, key_template: &str) -> String {
    let total = pagination.sample_total.unwrap_or(100);
    let key = key_template.replace("{path}", storage_path);
    format!("{{%- set total = store_get_or_set(key=\"{key}\", default={total}) -%}}\n")
}

/// Whether there is more, and how many elements this page has.
///
/// `at` is what says where this page is, `before` how many elements are ahead of it, and
/// `most` where a recording that never came to the end is taken to have one.
fn ending(pagination: &PaginationInfo, at: &str, before: &str, most: i64) -> String {
    if pagination.total_field.is_some() {
        return format!(
            "{{%- set has_more = {before} + limit < total -%}}\n\
             {{%- set left = total - {before} -%}}\n\
             {{%- set count = limit if has_more else left if left > 0 else 0 -%}}\n"
        );
    }
    match pagination.end {
        Some((end, length)) => format!(
            "{{%- set has_more = {at} < {end} -%}}\n\
             {{%- set count = limit if has_more else {length} if {at} == {end} else 0 -%}}\n"
        ),
        None => format!("{{%- set has_more = {at} < {most} -%}}\n{{%- set count = limit -%}}\n"),
    }
}

/// Generate preamble for offset-based pagination
pub(super) fn generate_offset_pagination_preamble(
    pagination: &PaginationInfo,
    storage_path: &str,
    pagination_storage_key_template: &str,
) -> String {
    let mut preamble = limit_of(pagination);
    let param = pagination.offset_param.as_deref();
    let param = param.or(pagination.offset_field.as_deref());
    preamble.push_str(&asked("offset", param, 0));
    if pagination.total_field.is_some() {
        preamble.push_str(&total_of(
            pagination,
            storage_path,
            pagination_storage_key_template,
        ));
    }
    preamble.push_str(&ending(pagination, "offset", "offset", 10_000));
    preamble
}

/// Generate preamble for cursor-based pagination
pub(super) fn generate_cursor_pagination_preamble(
    pagination: &PaginationInfo,
    storage_path: &str,
    pagination_storage_key_template: &str,
) -> String {
    let mut preamble = limit_of(pagination);
    if pagination.total_field.is_some() {
        preamble.push_str(&total_of(
            pagination,
            storage_path,
            pagination_storage_key_template,
        ));
    }

    // Which page the client asked for is written in the marker it was handed,
    // so the answer is decided by the request rather than by a counter on the
    // server. A counter makes the same request answer differently each time it
    // is made, which no cursor endpoint does, and leaves a client that retries
    // one page reading the next.
    if let Some(cursor_param) = pagination.cursor_param.as_deref() {
        let _ = writeln!(
            preamble,
            "{{%- set cursor = query.{cursor_param} | default(value=\"\") | split(pat=\"{CURSOR_MARK}\") -%}}"
        );
        // The prefix has to be checked before the number is read. A real
        // cursor is opaque and may carry the separator anywhere in it, and
        // asking Tera to read a chunk of base64 as an integer fails the whole render.
        preamble.push_str(
            "{%- set page_num = cursor | length > 2 and cursor[0] == \"page\" \
                 and cursor[1] | int(default=1) or 1 -%}\n",
        );
    } else {
        // No recording ever showed the parameter, so there is nothing in the
        // request to read and a counter is all that is left.
        let page_key = format!("{storage_path}.cursor.page");
        let _ = writeln!(
            preamble,
            "{{%- set page_num = store_incr(key=\"{page_key}\") -%}}"
        );
    }
    preamble.push_str(&ending(
        pagination,
        "page_num",
        "(page_num - 1) * limit",
        10,
    ));
    preamble
}

/// Generate preamble for page-based pagination
pub(super) fn generate_page_pagination_preamble(
    pagination: &PaginationInfo,
    storage_path: &str,
    pagination_storage_key_template: &str,
) -> String {
    let mut preamble = limit_of(pagination);
    preamble.push_str(&asked("page", pagination.page_param.as_deref(), 1));
    if pagination.total_field.is_some() {
        preamble.push_str(&total_of(
            pagination,
            storage_path,
            pagination_storage_key_template,
        ));
    }
    preamble.push_str(&ending(pagination, "page", "(page - 1) * limit", 10));
    preamble
}

/// Generate pagination field templates
pub(super) fn generate_pagination_fields(
    pagination: &PaginationInfo,
    pagination_fields: &mut FxHashSet<String>,
) -> Vec<String> {
    let mut fields = Vec::new();

    if let Some(ref total_field) = pagination.total_field {
        pagination_fields.insert(total_field.clone());
        fields.push(format!("  {}: {{{{ total }}}}", key(total_field)));
    }

    if let Some(ref offset_field) = pagination.offset_field {
        pagination_fields.insert(offset_field.clone());
        if pagination.pagination_type == PaginationType::Offset {
            fields.push(format!("  {}: {{{{ offset }}}}", key(offset_field)));
        } else if pagination.pagination_type == PaginationType::Cursor {
            fields.push(format!(
                "  {}: {{{{ (page_num - 1) * limit }}}}",
                key(offset_field)
            ));
        }
    }

    if let Some(ref limit_field) = pagination.limit_field {
        pagination_fields.insert(limit_field.clone());
        fields.push(format!("  {}: {{{{ limit }}}}", key(limit_field)));
    }

    if let Some(ref page_field) = pagination.page_field
        && pagination.pagination_type == PaginationType::Page
    {
        pagination_fields.insert(page_field.clone());
        fields.push(format!("  {}: {{{{ page }}}}", key(page_field)));
    }

    if let Some(ref has_more_field) = pagination.has_more_field {
        pagination_fields.insert(has_more_field.clone());
        fields.push(format!("  {}: {{{{ has_more }}}}", key(has_more_field)));
    }

    if let Some(ref next_field) = pagination.next_field {
        pagination_fields.insert(next_field.clone());
        fields.push(link_field(next_field, pagination, true));
    }

    if let Some(ref prev_field) = pagination.prev_field {
        pagination_fields.insert(prev_field.clone());
        fields.push(link_field(prev_field, pagination, false));
    }

    fields
}

/// Where a pagination link points.
///
/// The recording's own links are the ground truth: they say which host and path
/// the client is expected to come back to. Without one -- the first page has no
/// `previous`, and cursor pagination carries no URL at all -- the request's own
/// path is the closest thing to right, and a link back to the same mock is
/// worth more than an absolute one pointing nowhere. Inventing a host is not an
/// option: it is drawn again on every render, so `next` and `previous` in the
/// same answer would disagree about which endpoint they belong to.
fn link_target(link_base: Option<&str>) -> String {
    link_base.map_or_else(|| "{{ path }}".to_string(), ToString::to_string)
}

/// The field that leads to the page after this one, or before it.
fn link_field(field: &str, pagination: &PaginationInfo, is_next: bool) -> String {
    let there = match (&pagination.pagination_type, is_next) {
        (_, true) => "has_more",
        (PaginationType::Offset, false) => "offset > 0",
        (PaginationType::Cursor, false) => "page_num > 1",
        (PaginationType::Page, false) => "page > 1",
    };
    if pagination.links_are_numbers {
        let other = match (&pagination.pagination_type, is_next) {
            (PaginationType::Offset, true) => "offset + limit",
            (PaginationType::Offset, false) => "offset - limit if offset > limit else 0",
            (PaginationType::Cursor, true) => "page_num + 1",
            (PaginationType::Cursor, false) => "page_num - 1",
            (PaginationType::Page, true) => "page + 1",
            (PaginationType::Page, false) => "page - 1",
        };
        return format!(
            "  {}: {{% if {there} %}}{{{{ {other} }}}}{{% else %}}null{{% endif %}}",
            key(field)
        );
    }
    let target = match (&pagination.pagination_type, is_next) {
        (PaginationType::Cursor, _) => {
            let page = if is_next {
                "page_num + 1"
            } else {
                "page_num - 1"
            };
            format!("page{CURSOR_MARK}{{{{ {page} }}}}{CURSOR_MARK}{{{{ fake_token() }}}}")
        }
        (PaginationType::Offset, true) => link(pagination, "offset", "offset + limit"),
        (PaginationType::Offset, false) => link(
            pagination,
            "offset",
            "offset - limit if offset > limit else 0",
        ),
        (PaginationType::Page, true) => link(pagination, "page", "page + 1"),
        (PaginationType::Page, false) => link(pagination, "page", "page - 1"),
    };
    format!(
        "  {}: {{% if {there} %}}\"{target}\"{{% else %}}null{{% endif %}}",
        key(field)
    )
}

/// The URL of another page, in the client's own spelling.
fn link(pagination: &PaginationInfo, name: &str, value: &str) -> String {
    let base = link_target(pagination.link_base.as_deref());
    let mut parameters: Vec<String> = Vec::new();
    if !pagination.static_query_params.is_empty() {
        parameters.push(pagination.static_query_params.clone());
    }
    let param = match name {
        "page" => pagination.page_param.as_deref(),
        _ => pagination.offset_param.as_deref(),
    };
    parameters.push(format!("{}={{{{ {value} }}}}", param.unwrap_or(name)));
    // A client that is known never to ask for a size is not told to.
    let limit = pagination.limit_param.as_deref();
    if limit.is_some() || param.is_none() {
        parameters.push(format!("{}={{{{ limit }}}}", limit.unwrap_or("limit")));
    }
    format!("{base}?{}", parameters.join("&"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn cursor_info(cursor_param: Option<&str>) -> PaginationInfo {
        PaginationInfo {
            total_field: None,
            offset_field: None,
            limit_field: Some("limit".to_string()),
            next_field: Some("next_marker".to_string()),
            prev_field: None,
            has_more_field: None,
            sample_total: None,
            pagination_type: PaginationType::Cursor,
            static_query_params: String::new(),
            link_base: None,
            cursor_param: cursor_param.map(ToString::to_string),
            ..PaginationInfo::default()
        }
    }

    #[test]
    fn a_cursor_endpoint_answers_the_marker_it_was_given() {
        let preamble = generate_cursor_pagination_preamble(
            &cursor_info(Some("marker")),
            "api.docs",
            "api.{path}.total",
        );

        assert!(
            preamble.contains("query.marker"),
            "the page asked for is in the request: {preamble}"
        );
        assert!(
            !preamble.contains("store_incr"),
            "a counter makes the same request answer differently each time: {preamble}"
        );
        // A real marker is opaque and carries separators of its own; reading a
        // page number out of one without checking the prefix fails the render.
        assert!(
            preamble.contains("cursor[0] == \"page\""),
            "the marker's own prefix has to be checked first: {preamble}"
        );
    }

    #[test]
    fn a_cursor_endpoint_that_never_showed_its_parameter_falls_back_to_counting() {
        let preamble =
            generate_cursor_pagination_preamble(&cursor_info(None), "api.docs", "api.{path}.total");

        assert!(preamble.contains("store_incr"));
    }

    #[test]
    fn a_pagination_link_points_where_the_recording_pointed() {
        let to = |link_base: Option<&str>| PaginationInfo {
            pagination_type: PaginationType::Page,
            link_base: link_base.map(str::to_owned),
            ..PaginationInfo::default()
        };
        let next = link_field("next", &to(Some("https://api.example.com/v2/items")), true);
        assert!(
            next.contains("https://api.example.com/v2/items?page="),
            "{next}"
        );

        // With nothing recorded, the request's own path leads back here. A
        // freshly invented host is drawn again on every render, so `next` and
        // `previous` in one answer would disagree.
        let unknown = link_field("next", &to(None), true);
        assert!(unknown.contains("{{ path }}?page="), "{unknown}");
    }
}
