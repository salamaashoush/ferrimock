//! The regular expression of a [`UrlPattern`](super::UrlPattern).

use regex::{Captures, Regex};
use rustc_hash::FxHashMap;
use std::fmt;
use std::sync::{Arc, OnceLock};

/// A regular expression for a URL.
///
/// Most are a route such as `/users/:id`, which its segments tell as well. Those are
/// compiled only for [`captures`](Self::captures): a compiled one takes some 30 KB, and a
/// large set of mocks has thousands.
#[derive(Clone)]
pub struct UrlRegex(Kind);

#[derive(Clone)]
enum Kind {
    Route(Arc<Route>),
    Compiled(Regex),
}

struct Route {
    source: String,
    segments: Vec<Segment>,
    compiled: OnceLock<Option<Regex>>,
}

enum Segment {
    Literal(String),
    Param(String),
}

/// Beyond this it is compiled at once, so that one that is too large is refused.
const LONGEST_ROUTE: usize = 4096;

impl UrlRegex {
    /// # Errors
    ///
    /// When it is no regular expression, or too large a one.
    pub fn new(source: &str) -> Result<Self, regex::Error> {
        let route = (source.len() <= LONGEST_ROUTE)
            .then(|| Route::parse(source))
            .flatten();
        Ok(Self(match route {
            Some(route) => Kind::Route(Arc::new(route)),
            None => Kind::Compiled(Regex::new(source)?),
        }))
    }

    /// As it was written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match &self.0 {
            Kind::Route(route) => &route.source,
            Kind::Compiled(regex) => regex.as_str(),
        }
    }

    #[must_use]
    pub fn is_match(&self, text: &str) -> bool {
        match &self.0 {
            Kind::Route(route) => route.matches(text).is_some(),
            Kind::Compiled(regex) => regex.is_match(text),
        }
    }

    /// The names of its groups, in order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        let (route, compiled) = match &self.0 {
            Kind::Route(route) => (Some(route.params()), None),
            Kind::Compiled(regex) => (None, Some(regex.capture_names().flatten())),
        };
        route
            .into_iter()
            .flatten()
            .chain(compiled.into_iter().flatten())
    }

    /// Whether it has groups, named or not.
    #[must_use]
    pub fn has_groups(&self) -> bool {
        match &self.0 {
            Kind::Route(_) => true,
            Kind::Compiled(regex) => regex.captures_len() > 1,
        }
    }

    /// What the named groups took of `text`, or `None` where it does not match.
    #[must_use]
    pub fn named<'t>(&self, text: &'t str) -> Option<Vec<(&str, &'t str)>> {
        match &self.0 {
            Kind::Route(route) => route.matches(text),
            Kind::Compiled(regex) => {
                let taken = regex.captures(text)?;
                let names = regex.capture_names().flatten();
                Some(
                    names
                        .filter_map(|name| Some((name, taken.name(name)?.as_str())))
                        .collect(),
                )
            }
        }
    }

    #[must_use]
    pub fn captures<'t>(&self, text: &'t str) -> Option<Captures<'t>> {
        match &self.0 {
            Kind::Route(route) => route
                .compiled
                .get_or_init(|| Regex::new(&route.source).ok())
                .as_ref()?
                .captures(text),
            Kind::Compiled(regex) => regex.captures(text),
        }
    }

    /// How many leading segments of `path` it agrees with, a parameter with any.
    pub(crate) fn shared_segments(&self, path: &str) -> usize {
        let parts = path.strip_prefix('/').unwrap_or(path).split('/');
        match &self.0 {
            Kind::Route(route) => route
                .segments
                .iter()
                .zip(parts)
                .take_while(|(segment, part)| segment.takes(part))
                .count(),
            Kind::Compiled(regex) => {
                let source = regex.as_str().trim_start_matches('^');
                let source = source.strip_prefix('/').unwrap_or(source);
                source
                    .split('/')
                    .zip(parts)
                    .take_while(|(literal, part)| literal == part)
                    .count()
            }
        }
    }
}

impl From<Regex> for UrlRegex {
    fn from(regex: Regex) -> Self {
        Self(Kind::Compiled(regex))
    }
}

impl fmt::Display for UrlRegex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for UrlRegex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "UrlRegex({:?})", self.as_str())
    }
}

impl Segment {
    fn takes(&self, part: &str) -> bool {
        match self {
            Self::Literal(literal) => literal == part,
            Self::Param(_) => !part.is_empty(),
        }
    }
}

impl Route {
    fn parse(source: &str) -> Option<Self> {
        let route = crate::engine::routing::regex_to_matchit_route(source)?;
        let segments = route.strip_prefix('/')?.split('/').map(|segment| {
            let name = segment
                .strip_prefix('{')
                .and_then(|rest| rest.strip_suffix('}'));
            match name {
                // The name of a group begins with no digit, which is for the compiler to say.
                Some(name) if name.starts_with(|c: char| c.is_ascii_digit()) => None,
                Some(name) => Some(Segment::Param(name.to_owned())),
                None => Some(Segment::Literal(segment.to_owned())),
            }
        });
        Some(Self {
            source: source.to_owned(),
            segments: segments.collect::<Option<_>>()?,
            compiled: OnceLock::new(),
        })
    }

    fn params(&self) -> impl Iterator<Item = &str> {
        self.segments.iter().filter_map(|segment| match segment {
            Segment::Param(name) => Some(name.as_str()),
            Segment::Literal(_) => None,
        })
    }

    fn matches<'t>(&self, text: &'t str) -> Option<Vec<(&str, &'t str)>> {
        let mut parts = text.strip_prefix('/')?.split('/');
        let mut taken = Vec::new();
        for segment in &self.segments {
            let part = parts.next()?;
            if !segment.takes(part) {
                return None;
            }
            if let Segment::Param(name) = segment {
                taken.push((name.as_str(), part));
            }
        }
        parts.next().is_none().then_some(taken)
    }
}

/// The captures of a pattern as templates and handlers have them.
pub fn params_of(taken: Vec<(&str, &str)>) -> FxHashMap<String, String> {
    let kept = taken
        .into_iter()
        // A zero-segment `:name*` participates with an empty match, and MSW omits the
        // param entirely.
        .filter(|(name, value)| !value.is_empty() || super::repeat_capture_name(name).is_none());
    kept.map(|(name, value)| (super::capture_param_key(name).to_owned(), value.to_owned()))
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// A route has to answer as the expression that it stands for.
    #[test]
    fn a_route_is_what_its_expression_says() {
        let sources = [
            "^/users/(?P<id>[^/]+)$",
            "^/users/(?P<id>[^/]+)/posts/(?P<post>[^/]+)$",
            r"^/v1\.0/(?P<a>[^/]+)/x\-y$",
            "^/(?P<a>[^/]+)$",
            "^/(?P<a>[^/]+)/(?P<b>[^/]+)/$",
            "^/a//(?P<b>[^/]+)$",
        ];
        let paths = [
            "",
            "/",
            "//",
            "/users",
            "/users/",
            "/users/7",
            "/users/7/",
            "/users/7/posts/9",
            "/users//posts/9",
            "/v1.0/q/x-y",
            "/v1x0/q/x-y",
            "/v1.0/q/x-y/",
            "users/7",
            "/a//b",
            "/a/b",
            "/a/b/",
            "/users/a?b=/c",
            "/users/\n",
            "/users/é",
            "/USERS/7",
            " /users/7",
            "/users/7\n",
        ];
        for source in sources {
            let (ours, theirs) = (UrlRegex::new(source).unwrap(), Regex::new(source).unwrap());
            assert!(matches!(ours.0, Kind::Route(_)), "{source}");
            assert_eq!(
                ours.names().collect::<Vec<_>>(),
                theirs.capture_names().flatten().collect::<Vec<_>>()
            );
            let theirs = UrlRegex::from(theirs);
            for path in paths {
                assert_eq!(
                    ours.is_match(path),
                    theirs.is_match(path),
                    "{source} {path:?}"
                );
                assert_eq!(ours.named(path), theirs.named(path), "{source} {path:?}");
            }
        }
    }

    #[test]
    fn what_is_no_route_is_compiled_or_refused() {
        for source in [
            "^/users/[0-9]+$",
            "/users/(?P<id>[^/]+)",
            "^/a(?P<b>[^/]+)$",
            "^/files/(?P<__rpp>.+)$",
        ] {
            assert!(
                matches!(UrlRegex::new(source).unwrap().0, Kind::Compiled(_)),
                "{source}"
            );
        }
        assert!(UrlRegex::new("^/(?P<1a>[^/]+)$").is_err());
        assert!(UrlRegex::new("^/(").is_err());
    }
}
