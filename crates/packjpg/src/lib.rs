#![forbid(unsafe_code)]

pub mod aricoder;
pub mod bitops;
pub mod context;
pub mod error;
pub mod jpeg_codec;
pub mod math;
pub mod pipeline;
pub mod pjg_codec;
pub mod tables;

pub const VERSION: &str = "packJPG v2.5n";

pub use context::{CodecOptions, CustomSettings};
pub use error::{CodecError, ErrorTolerance, Format, StageId};
pub use pipeline::{compress, convert, convert_with_details, decompress, probe_format, ConvertDetails};
