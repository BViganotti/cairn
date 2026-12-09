//! Studio assets are compiled into the binary; there are no runtime files,
//! CDNs, fonts, or network dependencies.

pub const INDEX_HTML: &str = include_str!("../../../assets/index.html");
pub const APP_CSS: &str = include_str!("../../../assets/app.css");
pub const APP_JS: &str = include_str!("../../../assets/app.js");

pub fn index_html() -> &'static str {
    INDEX_HTML
}

pub fn app_css() -> &'static str {
    APP_CSS
}

pub fn app_js() -> &'static str {
    APP_JS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assets_are_embedded_and_original() {
        assert!(INDEX_HTML.contains("Cairn"));
        assert!(APP_CSS.contains("--accent"));
        assert!(APP_JS.contains("/api/query"));
        assert!(!INDEX_HTML.contains("http://"));
        assert!(!INDEX_HTML.contains("https://"));
        assert!(!APP_JS.contains("cdn."));
        assert!(!APP_CSS.contains("@import"));
    }
}
