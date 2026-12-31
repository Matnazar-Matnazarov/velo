//! Videos from the network: reads what lies behind an `http` or `https`
//! address as if it were a file.

mod feed;
mod http;
mod playlist;
mod stream;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
mod url;

pub use feed::{Chain, Feed, Next};
pub use http::{Client, Line, Response};
pub use playlist::{List, Master, Piece, Playlist, Sound, Variant};
pub use stream::{State, Stream};
pub use url::Url;
