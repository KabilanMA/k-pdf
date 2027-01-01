//! `k-pdf`: a small, low-memory PDF library.
//!
//! Reading a document:
//!
//! ```no_run
//! use k_pdf::{Document, TextExtractor};
//!
//! let doc = Document::open("file.pdf")?;
//! println!("PDF {} with {} pages", doc.version(), doc.page_count()?);
//!
//! let mut text = TextExtractor::new(&doc);
//! for page in doc.pages()? {
//!     println!("{}", text.extract_page(&page)?);
//! }
//! # Ok::<(), k_pdf::Error>(())
//! ```

mod bidi;
mod ccitt;
mod hash;
// JPEG decoding (jpeg-decoder, made part of k-pdf: see the module).
#[cfg(any(feature = "render", feature = "compress"))]
mod jpeg;
mod crypt;
#[cfg(feature = "compress")]
pub mod compress;
mod document;
pub mod edit;
mod encoding;
mod error;
mod filters;
mod forms;
mod layout;
mod links;
mod font;
mod object;
#[cfg(feature = "ocr")]
pub mod ocr;
mod parser;
pub mod read;
mod read_math;
#[cfg(feature = "compress")]
pub mod scan;
#[cfg(feature = "render")]
mod render;
pub mod search;
mod std14;
mod text;
#[cfg(feature = "tts")]
pub mod tts;
pub mod update;
mod writer;
mod xref;
#[doc(hidden)]
pub mod zlib;

pub use document::{Document, Metadata, Page};
pub use encoding::decode_text_string;
pub use error::{Error, Result};
pub use filters::Decoded;
pub use layout::reading_order;
pub use links::{outline, page_links, Link, LinkTarget, OutlineItem};
pub use object::{Dictionary, ObjRef, Object, Stream};
pub use text::{chars_to_string, TextChar, TextExtractor};
pub use forms::{fill_form, form_fields, ChoiceOption, FieldKind, FieldValue, FormField, Widget};
pub use writer::{write_document, write_document_with_changes, write_document_with_options, write_with_page_order, Changes, WriteOptions};
#[cfg(feature = "render")]
pub use render::{dark::dark_page_color, RenderedPage, Renderer};
