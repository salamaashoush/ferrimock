//! GraphQL executable document AST parser for operation selection, type
//! detection, and introspection analysis (including fragment spreads).
//!
//! When built with the `spec` feature, this uses `async_graphql_parser` for
//! full specification-compliant AST parsing. When built with `graphql` alone
//! (without `spec`), a self-contained lexer/parser provides equivalent
//! extraction for comments, block strings, fragments, multiple operations,
//! and nested fragment spreads.

use rustc_hash::{FxHashMap, FxHashSet};

use crate::types::{GraphQLOperationType, IntrospectionMatcher};

/// Introspection fields reachable from an operation (directly or through
/// fragment spreads and inline fragments).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IntrospectionFlags {
    /// Operation selects `__schema`.
    pub schema: bool,
    /// Operation selects `__type`.
    pub type_field: bool,
    /// Operation selects `__typename`.
    pub typename: bool,
}

impl IntrospectionFlags {
    /// Whether this operation satisfies the given [`IntrospectionMatcher`].
    #[must_use]
    pub const fn matches(self, matcher: &IntrospectionMatcher) -> bool {
        match matcher {
            IntrospectionMatcher::Any => self.schema || self.type_field || self.typename,
            IntrospectionMatcher::Schema => self.schema,
            IntrospectionMatcher::Type => self.type_field,
            IntrospectionMatcher::TypeName => self.typename,
        }
    }
}

/// One parsed operation inside a GraphQL executable document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedOperation {
    /// Declared operation name, or `None` for an anonymous operation.
    pub name: Option<String>,
    /// Operation root kind (`query`, `mutation`, or `subscription`).
    pub operation_type: GraphQLOperationType,
    /// Introspection fields reachable from this operation's selection set.
    pub introspection: IntrospectionFlags,
}

/// Parsed GraphQL executable document with resolved operation metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedDocument {
    operations: Vec<ParsedOperation>,
}

impl ParsedDocument {
    /// Parse a GraphQL executable document into structured operations.
    pub fn parse(source: &str) -> crate::Result<Self> {
        #[cfg(feature = "spec")]
        {
            parse_with_async_graphql(source)
        }
        #[cfg(not(feature = "spec"))]
        {
            parse_fallback(source)
        }
    }

    /// All operations declared in the document.
    #[must_use]
    pub fn operations(&self) -> &[ParsedOperation] {
        &self.operations
    }

    /// Select the operation to execute according to GraphQL `GetOperation`:
    ///
    /// - If `operation_name` is `Some(name)` (non-empty), select the matching
    ///   named operation.
    /// - Otherwise, if the document contains exactly one operation, select it.
    /// - Multiple operations without an `operation_name` are ambiguous and
    ///   return `None`.
    #[must_use]
    pub fn select_operation(&self, operation_name: Option<&str>) -> Option<&ParsedOperation> {
        if let Some(wanted) = operation_name.filter(|s| !s.is_empty()) {
            return self
                .operations
                .iter()
                .find(|op| op.name.as_deref() == Some(wanted));
        }
        if self.operations.len() == 1 {
            self.operations.first()
        } else {
            None
        }
    }

    /// Operation name of the selected operation, if named.
    #[must_use]
    pub fn operation_name(&self, operation_name: Option<&str>) -> Option<&str> {
        self.select_operation(operation_name)
            .and_then(|op| op.name.as_deref())
    }

    /// Operation type of the selected operation.
    #[must_use]
    pub fn operation_type(&self, operation_name: Option<&str>) -> Option<GraphQLOperationType> {
        self.select_operation(operation_name)
            .map(|op| op.operation_type)
    }

    /// Whether the selected operation is a `mutation`.
    #[must_use]
    pub fn is_mutation(&self, operation_name: Option<&str>) -> bool {
        self.operation_type(operation_name) == Some(GraphQLOperationType::Mutation)
    }

    /// Whether the selected operation is a `subscription`.
    #[must_use]
    pub fn is_subscription(&self, operation_name: Option<&str>) -> bool {
        self.operation_type(operation_name) == Some(GraphQLOperationType::Subscription)
    }

    /// Whether the selected operation matches the given introspection rule.
    #[must_use]
    pub fn matches_introspection(
        &self,
        matcher: &IntrospectionMatcher,
        operation_name: Option<&str>,
    ) -> bool {
        self.select_operation(operation_name)
            .is_some_and(|op| op.introspection.matches(matcher))
    }
}

#[cfg(feature = "spec")]
fn walk_selection_set<'a>(
    selection_set: &'a async_graphql_parser::types::SelectionSet,
    fragments: &FxHashMap<&'a str, &'a async_graphql_parser::types::FragmentDefinition>,
    visited: &mut FxHashSet<&'a str>,
    flags: &mut IntrospectionFlags,
) {
    use async_graphql_parser::types::Selection;

    for item in &selection_set.items {
        match &item.node {
            Selection::Field(field) => {
                match field.node.name.node.as_str() {
                    "__schema" => flags.schema = true,
                    "__type" => flags.type_field = true,
                    "__typename" => flags.typename = true,
                    _ => {}
                }
                walk_selection_set(&field.node.selection_set.node, fragments, visited, flags);
            }
            Selection::InlineFragment(inline) => {
                walk_selection_set(&inline.node.selection_set.node, fragments, visited, flags);
            }
            Selection::FragmentSpread(spread) => {
                let name = spread.node.fragment_name.node.as_str();
                if visited.insert(name)
                    && let Some(fragment) = fragments.get(name)
                {
                    walk_selection_set(&fragment.selection_set.node, fragments, visited, flags);
                }
            }
        }
    }
}

#[cfg(feature = "spec")]
fn parse_with_async_graphql(source: &str) -> crate::Result<ParsedDocument> {
    use async_graphql_parser::types::{DocumentOperations, FragmentDefinition, OperationType};

    let document = async_graphql_parser::parse_query(source)
        .map_err(|e| crate::mp_err!("Invalid GraphQL document: {e}"))?;

    let fragments: FxHashMap<&str, &FragmentDefinition> = document
        .fragments
        .iter()
        .map(|(name, frag)| (name.as_str(), &frag.node))
        .collect();

    let map_op_type = |ty: OperationType| match ty {
        OperationType::Query => GraphQLOperationType::Query,
        OperationType::Mutation => GraphQLOperationType::Mutation,
        OperationType::Subscription => GraphQLOperationType::Subscription,
    };

    let mut operations = Vec::new();
    match &document.operations {
        DocumentOperations::Single(op) => {
            let mut flags = IntrospectionFlags::default();
            let mut visited = FxHashSet::default();
            walk_selection_set(
                &op.node.selection_set.node,
                &fragments,
                &mut visited,
                &mut flags,
            );
            operations.push(ParsedOperation {
                name: None,
                operation_type: map_op_type(op.node.ty),
                introspection: flags,
            });
        }
        DocumentOperations::Multiple(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_by(|(a, _), (b, _)| a.as_str().cmp(b.as_str()));
            for (name, op) in entries {
                let mut flags = IntrospectionFlags::default();
                let mut visited = FxHashSet::default();
                walk_selection_set(
                    &op.node.selection_set.node,
                    &fragments,
                    &mut visited,
                    &mut flags,
                );
                operations.push(ParsedOperation {
                    name: Some(name.to_string()),
                    operation_type: map_op_type(op.node.ty),
                    introspection: flags,
                });
            }
        }
    }

    if operations.is_empty() {
        return Err(crate::mp_err!("GraphQL document contains no operations"));
    }

    Ok(ParsedDocument { operations })
}

// ---------------------------------------------------------------------------
// Self-contained fallback GraphQL executable document parser (when `spec` /
// `async-graphql-parser` is not enabled).
// ---------------------------------------------------------------------------

#[cfg(not(feature = "spec"))]
#[derive(Debug, Clone, PartialEq, Eq)]
enum Token<'a> {
    Name(&'a str),
    LBrace,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Spread,
    Colon,
    At,
    Other,
}

#[cfg(not(feature = "spec"))]
fn tokenize(source: &str) -> Vec<Token<'_>> {
    let bytes = source.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;

    while i < bytes.len() {
        let Some(&b) = bytes.get(i) else { break };
        match b {
            // Ignored whitespace and commas (GraphQL insignificant commas)
            b' ' | b'\t' | b'\r' | b'\n' | b',' => {
                i += 1;
            }
            // UTF-8 BOM
            0xEF if bytes.get(i..i + 3) == Some(&[0xEF, 0xBB, 0xBF]) => {
                i += 3;
            }
            // Line comment: `# ... \n`
            b'#' => {
                i += 1;
                while let Some(&c) = bytes.get(i) {
                    i += 1;
                    if c == b'\n' || c == b'\r' {
                        break;
                    }
                }
            }
            // Block string `"""..."""` or regular string `"..."`
            b'"' => {
                if bytes.get(i..i + 3) == Some(b"\"\"\"") {
                    i += 3;
                    while i < bytes.len() {
                        if bytes.get(i..i + 4) == Some(b"\\\"\"\"") {
                            i += 4;
                        } else if bytes.get(i..i + 3) == Some(b"\"\"\"") {
                            i += 3;
                            break;
                        } else {
                            i += 1;
                        }
                    }
                } else {
                    i += 1;
                    while let Some(&c) = bytes.get(i) {
                        i += 1;
                        if c == b'\\' {
                            i = i.saturating_add(1).min(bytes.len());
                        } else if c == b'"' {
                            break;
                        }
                    }
                }
                tokens.push(Token::Other);
            }
            b'{' => {
                tokens.push(Token::LBrace);
                i += 1;
            }
            b'}' => {
                tokens.push(Token::RBrace);
                i += 1;
            }
            b'(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            b')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            b'[' => {
                tokens.push(Token::LBracket);
                i += 1;
            }
            b']' => {
                tokens.push(Token::RBracket);
                i += 1;
            }
            b':' => {
                tokens.push(Token::Colon);
                i += 1;
            }
            b'@' => {
                tokens.push(Token::At);
                i += 1;
            }
            b'.' if bytes.get(i..i + 3) == Some(b"...") => {
                tokens.push(Token::Spread);
                i += 3;
            }
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let start = i;
                i += 1;
                while let Some(&ch) = bytes.get(i) {
                    if ch.is_ascii_alphanumeric() || ch == b'_' {
                        i += 1;
                    } else {
                        break;
                    }
                }
                if let Some(ident) = source.get(start..i) {
                    tokens.push(Token::Name(ident));
                }
            }
            _ => {
                tokens.push(Token::Other);
                i += 1;
            }
        }
    }

    tokens
}

#[cfg(not(feature = "spec"))]
#[derive(Default)]
struct RawSelectionInfo<'a> {
    flags: IntrospectionFlags,
    spreads: Vec<&'a str>,
}

#[cfg(not(feature = "spec"))]
fn skip_balanced(tokens: &[Token<'_>], idx: &mut usize, open: &Token<'_>, close: &Token<'_>) {
    if tokens.get(*idx) != Some(open) {
        return;
    }
    *idx += 1;
    let mut depth = 1usize;
    while *idx < tokens.len() && depth > 0 {
        if tokens.get(*idx) == Some(open) {
            depth += 1;
        } else if tokens.get(*idx) == Some(close) {
            depth -= 1;
        }
        *idx += 1;
    }
}

#[cfg(not(feature = "spec"))]
fn skip_directives(tokens: &[Token<'_>], idx: &mut usize) {
    while tokens.get(*idx) == Some(&Token::At) {
        *idx += 1;
        if matches!(tokens.get(*idx), Some(Token::Name(_))) {
            *idx += 1;
        }
        if tokens.get(*idx) == Some(&Token::LParen) {
            skip_balanced(tokens, idx, &Token::LParen, &Token::RParen);
        }
    }
}

#[cfg(not(feature = "spec"))]
fn parse_selection_set<'a>(tokens: &[Token<'a>], idx: &mut usize) -> RawSelectionInfo<'a> {
    let mut info = RawSelectionInfo::default();
    if tokens.get(*idx) != Some(&Token::LBrace) {
        return info;
    }
    *idx += 1;

    while let Some(tok) = tokens.get(*idx) {
        match tok {
            Token::RBrace => {
                *idx += 1;
                break;
            }
            Token::Spread => {
                *idx += 1;
                match tokens.get(*idx) {
                    // Inline fragment: `... on Type { ... }`
                    Some(Token::Name("on")) => {
                        *idx += 1;
                        if matches!(tokens.get(*idx), Some(Token::Name(_))) {
                            *idx += 1;
                        }
                        skip_directives(tokens, idx);
                        if tokens.get(*idx) == Some(&Token::LBrace) {
                            let nested = parse_selection_set(tokens, idx);
                            merge_raw(&mut info, nested);
                        }
                    }
                    // Inline fragment without type condition: `... @dir { ... }` or `... { ... }`
                    Some(Token::At | Token::LBrace) => {
                        skip_directives(tokens, idx);
                        if tokens.get(*idx) == Some(&Token::LBrace) {
                            let nested = parse_selection_set(tokens, idx);
                            merge_raw(&mut info, nested);
                        }
                    }
                    // Named fragment spread: `...FragName`
                    Some(Token::Name(frag_name)) => {
                        info.spreads.push(*frag_name);
                        *idx += 1;
                        skip_directives(tokens, idx);
                    }
                    _ => {}
                }
            }
            Token::Name(first_name) => {
                *idx += 1;
                // Handle optional alias: `alias: fieldName`
                let field_name = if tokens.get(*idx) == Some(&Token::Colon) {
                    *idx += 1;
                    if let Some(Token::Name(real_name)) = tokens.get(*idx) {
                        *idx += 1;
                        *real_name
                    } else {
                        *first_name
                    }
                } else {
                    *first_name
                };

                match field_name {
                    "__schema" => info.flags.schema = true,
                    "__type" => info.flags.type_field = true,
                    "__typename" => info.flags.typename = true,
                    _ => {}
                }

                if tokens.get(*idx) == Some(&Token::LParen) {
                    skip_balanced(tokens, idx, &Token::LParen, &Token::RParen);
                }
                skip_directives(tokens, idx);
                if tokens.get(*idx) == Some(&Token::LBrace) {
                    let nested = parse_selection_set(tokens, idx);
                    merge_raw(&mut info, nested);
                }
            }
            _ => {
                *idx += 1;
            }
        }
    }

    info
}

#[cfg(not(feature = "spec"))]
fn merge_raw<'a>(target: &mut RawSelectionInfo<'a>, other: RawSelectionInfo<'a>) {
    target.flags.schema |= other.flags.schema;
    target.flags.type_field |= other.flags.type_field;
    target.flags.typename |= other.flags.typename;
    target.spreads.extend(other.spreads);
}

#[cfg(not(feature = "spec"))]
fn resolve_flags<'a>(
    info: &RawSelectionInfo<'a>,
    fragments: &FxHashMap<&'a str, RawSelectionInfo<'a>>,
    visited: &mut FxHashSet<&'a str>,
    out: &mut IntrospectionFlags,
) {
    out.schema |= info.flags.schema;
    out.type_field |= info.flags.type_field;
    out.typename |= info.flags.typename;
    for &spread in &info.spreads {
        if visited.insert(spread)
            && let Some(frag) = fragments.get(spread)
        {
            resolve_flags(frag, fragments, visited, out);
        }
    }
}

#[cfg(not(feature = "spec"))]
fn parse_fallback(source: &str) -> crate::Result<ParsedDocument> {
    let tokens = tokenize(source);
    let mut idx = 0usize;
    let mut raw_ops: Vec<(Option<String>, GraphQLOperationType, RawSelectionInfo<'_>)> = Vec::new();
    let mut fragments: FxHashMap<&str, RawSelectionInfo<'_>> = FxHashMap::default();

    while let Some(tok) = tokens.get(idx) {
        match tok {
            Token::LBrace => {
                let info = parse_selection_set(&tokens, &mut idx);
                raw_ops.push((None, GraphQLOperationType::Query, info));
            }
            Token::Name("query" | "mutation" | "subscription") => {
                let op_type = match tok {
                    Token::Name("mutation") => GraphQLOperationType::Mutation,
                    Token::Name("subscription") => GraphQLOperationType::Subscription,
                    _ => GraphQLOperationType::Query,
                };
                idx += 1;
                let name = if let Some(Token::Name(n)) = tokens.get(idx) {
                    idx += 1;
                    Some((*n).to_string())
                } else {
                    None
                };
                if tokens.get(idx) == Some(&Token::LParen) {
                    skip_balanced(&tokens, &mut idx, &Token::LParen, &Token::RParen);
                }
                skip_directives(&tokens, &mut idx);
                if tokens.get(idx) != Some(&Token::LBrace) {
                    return Err(crate::mp_err!(
                        "Invalid GraphQL operation: expected selection set"
                    ));
                }
                let info = parse_selection_set(&tokens, &mut idx);
                raw_ops.push((name, op_type, info));
            }
            Token::Name("fragment") => {
                idx += 1;
                let Some(Token::Name(frag_name)) = tokens.get(idx) else {
                    return Err(crate::mp_err!("Invalid GraphQL fragment: missing name"));
                };
                idx += 1;
                if tokens.get(idx) == Some(&Token::Name("on")) {
                    idx += 1;
                    if matches!(tokens.get(idx), Some(Token::Name(_))) {
                        idx += 1;
                    }
                }
                skip_directives(&tokens, &mut idx);
                let info = parse_selection_set(&tokens, &mut idx);
                fragments.insert(*frag_name, info);
            }
            _ => {
                return Err(crate::mp_err!("Unexpected token in GraphQL document"));
            }
        }
    }

    if raw_ops.is_empty() {
        return Err(crate::mp_err!("GraphQL document contains no operations"));
    }

    let operations = raw_ops
        .into_iter()
        .map(|(name, operation_type, raw)| {
            let mut introspection = IntrospectionFlags::default();
            let mut visited = FxHashSet::default();
            resolve_flags(&raw, &fragments, &mut visited, &mut introspection);
            ParsedOperation {
                name,
                operation_type,
                introspection,
            }
        })
        .collect();

    Ok(ParsedDocument { operations })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn parses_leading_comment_and_fragment_before_operation() {
        let source = r"
            # mutation FakeMutation { deleteEverything }
            fragment UserFields on User {
                id
                name
            }
            query GetUser($id: ID!) {
                user(id: $id) {
                    ...UserFields
                }
            }
        ";
        let doc = ParsedDocument::parse(source).unwrap();
        assert_eq!(doc.operation_name(None), Some("GetUser"));
        assert_eq!(doc.operation_type(None), Some(GraphQLOperationType::Query));
        assert!(!doc.is_mutation(None));
    }

    #[test]
    fn selects_named_operation_in_multi_operation_document() {
        let source = r"
            query GetUser { user { id } }
            mutation CreateUser { createUser { id } }
            subscription OnUser { userCreated { id } }
        ";
        let doc = ParsedDocument::parse(source).unwrap();
        assert_eq!(doc.select_operation(None), None);
        assert_eq!(
            doc.operation_type(Some("GetUser")),
            Some(GraphQLOperationType::Query)
        );
        assert_eq!(
            doc.operation_type(Some("CreateUser")),
            Some(GraphQLOperationType::Mutation)
        );
        assert_eq!(
            doc.operation_type(Some("OnUser")),
            Some(GraphQLOperationType::Subscription)
        );
        assert!(doc.is_mutation(Some("CreateUser")));
        assert!(doc.is_subscription(Some("OnUser")));
    }

    #[test]
    fn detects_introspection_inside_fragment_spread() {
        let source = r"
            fragment MetaFields on Query {
                __schema {
                    types { name }
                }
            }
            query InspectAll {
                ...MetaFields
            }
        ";
        let doc = ParsedDocument::parse(source).unwrap();
        assert!(doc.matches_introspection(&IntrospectionMatcher::Schema, None));
        assert!(doc.matches_introspection(&IntrospectionMatcher::Any, None));
        assert!(!doc.matches_introspection(&IntrospectionMatcher::Type, None));
        assert!(!doc.matches_introspection(&IntrospectionMatcher::TypeName, None));
    }

    #[test]
    fn distinguishes_type_and_typename_introspection() {
        let source = r#"query { __type(name: "User") { name __typename } }"#;
        let doc = ParsedDocument::parse(source).unwrap();
        assert!(doc.matches_introspection(&IntrospectionMatcher::Type, None));
        assert!(doc.matches_introspection(&IntrospectionMatcher::TypeName, None));
        assert!(!doc.matches_introspection(&IntrospectionMatcher::Schema, None));

        let only_typename = "query { user { __typename } }";
        let doc2 = ParsedDocument::parse(only_typename).unwrap();
        assert!(!doc2.matches_introspection(&IntrospectionMatcher::Type, None));
        assert!(doc2.matches_introspection(&IntrospectionMatcher::TypeName, None));
    }
}
