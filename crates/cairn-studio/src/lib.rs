//! Embeddable Studio assets and route metadata.

pub mod assets;

pub use assets::{app_css, app_js, index_html, APP_CSS, APP_JS, INDEX_HTML};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
