//! The editor behind F4, for text and hex in files of any size. The engine
//! comes from Oxied by the same author: a file stays where it is, and what
//! is changed is a tree of pieces over it.

pub mod archived;
pub mod bytes;
mod codepages;
pub mod document;
pub mod editor;
pub mod encoding;
pub mod find;
mod hex;
mod lines;
pub mod on_device;
mod pieces;
mod rows;
pub mod save;

pub use editor::{Editor, Move, Region, Shown, View};
pub use encoding::Encoding;
pub use find::Finder;
pub use save::{Failure, Files};
