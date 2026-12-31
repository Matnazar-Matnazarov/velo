//! Videos from the network: reads what lies behind an `http` or `https`
//! address as if it were a file.

mod http;
mod stream;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
mod url;

pub use http::{Client, Line, Response};
pub use stream::{State, Stream};
pub use url::Url;
