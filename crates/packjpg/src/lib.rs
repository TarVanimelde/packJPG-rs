#![forbid(unsafe_code)]

//! Pure-Rust, 100% bit-identical port of **packJPG v2.5n** for lossless JPEG
//! recompression.
//!
//! Compresses baseline, extended-sequential, progressive, grayscale, YCbCr,
//! and CMYK/YCCK JPEGs into `.pjg` streams and restores exact byte-for-byte
//! identical `.jpg` files with zero third-party runtime dependencies and
//! strict safe-Rust memory guarantees.
//!
//! # Example
//!
//! ```
//! use packjpg::{compress, decompress, probe_format, CodecOptions, Format};
//!
//! // Minimal valid 8x8 grayscale baseline JPEG
//! let mut jpg = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
//! jpg.extend([16u8; 64]);
//! jpg.extend_from_slice(&[
//!     0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00,
//!     0xFF, 0xC4, 0x00, 0x1F, 0x00,
//!     0x00, 0x01, 0x05, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
//!     0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B,
//!     0xFF, 0xC4, 0x00, 0x14, 0x10,
//!     0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
//!     0x00,
//!     0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00,
//!     0x1F, 0xFF, 0xD9,
//! ]);
//!
//! assert_eq!(probe_format(&jpg), Format::Jpg);
//! let opts = CodecOptions::default();
//! let pjg = compress(&jpg, &opts)?;
//! assert_eq!(probe_format(&pjg), Format::Pjg);
//!
//! let restored = decompress(&pjg, &opts)?;
//! assert_eq!(restored, jpg);
//! # Ok::<(), packjpg::CodecError>(())
//! ```

#[cfg(feature = "internal")]
pub mod aricoder;
#[cfg(not(feature = "internal"))]
#[allow(dead_code)]
mod aricoder;
#[cfg(feature = "internal")]
pub mod bitops;
#[cfg(not(feature = "internal"))]
#[allow(dead_code)]
mod bitops;
#[cfg(feature = "internal")]
pub mod context;
#[cfg(not(feature = "internal"))]
#[allow(dead_code)]
mod context;
#[cfg(feature = "internal")]
pub mod error;
#[cfg(not(feature = "internal"))]
#[allow(dead_code)]
mod error;
#[cfg(feature = "internal")]
pub mod jpeg_codec;
#[cfg(not(feature = "internal"))]
#[allow(dead_code)]
mod jpeg_codec;
#[cfg(feature = "internal")]
pub mod math;
#[cfg(not(feature = "internal"))]
#[allow(dead_code)]
mod math;
#[cfg(feature = "internal")]
pub mod pipeline;
#[cfg(not(feature = "internal"))]
#[allow(dead_code)]
mod pipeline;
#[cfg(feature = "internal")]
pub mod pjg_codec;
#[cfg(not(feature = "internal"))]
#[allow(dead_code)]
mod pjg_codec;
#[cfg(feature = "internal")]
pub mod tables;
#[cfg(not(feature = "internal"))]
#[allow(dead_code)]
mod tables;

/// Upstream packJPG format compatibility version string.
pub const VERSION: &str = "packJPG v2.5n";

pub use context::{CodecOptions, CustomSettings};
pub use error::{CodecError, ErrorTolerance, Format, StageId};
pub use pipeline::{
    compress, convert, convert_verified, convert_with_details, decompress, probe_format,
    ConvertDetails,
};
