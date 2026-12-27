//! Fake data generators for realistic mock responses
//!
//! This crate provides generators for various types of fake data used in HTTP mocking:
//! - Identifiers (UUIDs, tokens, hashes)
//! - Company data (names, departments, job titles)
//! - Internet data (emails, URLs, IPs, user agents)
//! - Finance data (credit cards, currencies)
//! - Files (PDFs, images, downloads)
//! - Identity data (names, SSNs, demographics)
//! - Contact data (phones, addresses)
//! - Date/time data (timestamps, durations)
//! - Text data (lorem ipsum, descriptions)
//! - Location data (cities, countries, coordinates)
//! - Web data (HTML, JSON, XML responses)
//!
//! `distribution` is the shape a value takes over its support. It lives here
//! rather than beside the entity world because a template calling `fake_*` draws
//! values too, and the world reaches down for its generators rather than the
//! other way round.

// Image generation involves intentional precision loss for graphics operations
#![allow(clippy::cast_precision_loss)]
#![allow(clippy::cast_possible_truncation)]
#![allow(clippy::cast_possible_wrap)]
#![allow(clippy::cast_lossless)]
// Pixel and cell coordinates are derived from unsigned dimensions and clamped
// or floored to a non-negative value before the cast, so there is no sign to
// lose; the lint cannot see the clamp.
#![allow(clippy::cast_sign_loss)]

#[cfg(feature = "fake-media")]
mod canvas;
#[cfg(feature = "fake-media")]
pub mod codes;
pub mod company;
pub mod contact;
pub mod datetime;
pub mod distribution;
#[cfg(feature = "fake-media")]
pub mod document;
#[cfg(feature = "fake-media")]
pub mod files;
pub mod finance;
#[cfg(feature = "fake-media")]
mod font;
pub mod formats;
pub mod identifiers;
pub mod identity;
pub mod internet;
pub mod location;
#[cfg(feature = "fake-media")]
mod matter;
#[cfg(feature = "fake-media")]
pub mod pdf;
#[cfg(feature = "fake-media")]
pub mod pictures;
pub mod place;
#[cfg(feature = "fake-media")]
mod presets;
pub mod prose;
pub mod range;
pub mod records;
pub mod rng;
pub mod text;
pub mod web;
#[cfg(feature = "fake-media")]
pub(crate) mod writing;

// Re-export commonly used functions
#[cfg(feature = "fake-media")]
pub use codes::*;
pub use company::*;
pub use contact::*;
pub use datetime::*;
#[cfg(feature = "fake-media")]
pub use document::{Extras as PdfExtras, PdfPreset, PdfSpec, fake_pdf_document};
#[cfg(feature = "fake-media")]
pub use files::*;
pub use finance::*;
pub use formats::{fake_html, fake_markdown, fake_pattern};
pub use identifiers::*;
pub use identity::*;
pub use internet::*;
pub use location::*;
pub use place::{Place, place_in, place_of, places};
pub use prose::*;
pub use records::*;
pub use text::*;
pub use web::*;
