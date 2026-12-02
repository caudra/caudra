//! PDF files, read with [`caudra_pdf`] in a short-lived engine process.

pub mod engine;
pub mod output;

pub use output::{PdfAction, PdfOutput};
