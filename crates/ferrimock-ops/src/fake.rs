//! Fake values, images, documents and files.
//!
//! The operations are those of `ferrimock::services`; a request says in a plain
//! struct what to make, and the answer has the bytes.

pub use ferrimock::services::fake_data::{
    FakeDataInput, GeneratorInfo, find, generate, generate_values, list_generators, shown,
};
#[cfg(feature = "fake-media")]
pub use ferrimock::services::fake_file::{FakeFile, FakeFileRequest, file_formats, generate_file};
#[cfg(feature = "fake-media")]
pub use ferrimock::services::fake_image::{
    FakeImageRequest, FakeImageResult, IMAGE_FORMATS, IMAGE_TYPES, generate_images, image_styles,
    size_of,
};
#[cfg(feature = "fake-media")]
pub use ferrimock::services::fake_pdf::{
    FakePdfOutput, FakePdfRequest, generate_pdf, generate_pdfs,
};
pub use ferrimock::services::template::{TemplateInput, render};

#[cfg(feature = "server")]
#[path = "fake_server.rs"]
mod server;
#[cfg(feature = "server")]
pub use server::router;
