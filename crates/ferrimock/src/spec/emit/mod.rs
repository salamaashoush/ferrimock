//! Back ends: binding a schema to the ordinary mocks that serve it.

pub mod live;
pub mod mcp;
pub mod rest;

pub use live::{SPEC_PRIORITY, bind_graphql};
pub use mcp::bind_mcp;
pub use rest::bind_rest;
